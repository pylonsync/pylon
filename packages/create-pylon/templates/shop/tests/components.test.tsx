import { afterEach, describe, expect, mock, test } from "bun:test";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { ProductCard } from "../components/shop/product-card";
import { CheckoutForm, useCheckoutDraft } from "../components/shop/checkout-form";
import { CartSheet } from "../components/shop/cart-sheet";
import { OrderTabs } from "../components/dashboard/order-tabs";
import { OrderList } from "../components/dashboard/order-list";
import { RestockDialog } from "../components/dashboard/restock-dialog";
import { CancelOrderDialog } from "../components/dashboard/cancel-order-dialog";
import { cartTotals, isSale, parseUnits, tabStatuses, type OrderRow, type ProductRow } from "../lib/shop";

afterEach(cleanup);

// The components take data as props and report changes through callbacks,
// because the page containers own `db` and `callFn`. No mocking is needed.

const product = (slug: string, priceCents: number, stock: number): ProductRow => ({
  id: slug,
  slug,
  name: slug.replace(/^\w/, (c) => c.toUpperCase()),
  priceCents,
  image: "",
  stock,
});

const terms = { flatCents: 600, freeOverCents: 5000 };

describe("ProductCard", () => {
  test("adds a product to the cart", () => {
    const onAdd = mock(() => {});
    render(<ProductCard product={product("fig", 3200, 5)} qty={0} onAdd={onAdd} onSet={() => {}} />);
    fireEvent.click(screen.getByRole("button", { name: "Add to cart" }));
    expect(onAdd).toHaveBeenCalledTimes(1);
    expect(screen.getByText("5 in stock")).toBeDefined();
  });

  test("shows a stepper when the product is in the cart and stops at the stock", () => {
    const onSet = mock((_: number) => {});
    render(<ProductCard product={product("fig", 3200, 2)} qty={2} onAdd={() => {}} onSet={onSet} />);
    const add = screen.getByRole("button", { name: "Add one Fig" });
    expect(add.hasAttribute("disabled") || add.getAttribute("aria-disabled") === "true").toBe(true);
    fireEvent.click(screen.getByRole("button", { name: "Remove one Fig" }));
    expect(onSet.mock.calls[0][0]).toBe(1);
  });

  test("a sold-out product has no cart button", () => {
    render(<ProductCard product={product("fig", 3200, 0)} qty={0} onAdd={() => {}} onSet={() => {}} />);
    expect(screen.queryByRole("button", { name: "Add to cart" })).toBeNull();
    expect(screen.getAllByText("Sold out").length).toBeGreaterThan(0);
  });
});

describe("cartTotals", () => {
  test("adds flat shipping under the threshold", () => {
    const totals = cartTotals([{ product: product("fig", 1900, 5), qty: 2 }], terms);
    expect(totals).toEqual({ count: 2, subtotal: 3800, shipping: 600, total: 4400, remaining: 1200 });
  });

  test("ships free at the threshold", () => {
    expect(cartTotals([{ product: product("fig", 2500, 5), qty: 2 }], terms).shipping).toBe(0);
  });
});

/** A cart sheet whose caller keeps the checkout draft, like the storefront. */
function Sheet({
  rows,
  placing = false,
  onSetQty = () => {},
  onCheckout,
}: {
  rows: Array<{ product: ProductRow; qty: number }>;
  placing?: boolean;
  onSetQty?: (slug: string, qty: number) => void;
  onCheckout: (details: { name: string; email: string }) => Promise<string | null>;
}) {
  const draft = useCheckoutDraft();
  return (
    <CartSheet
      open
      onOpenChange={() => {}}
      entries={rows}
      totals={cartTotals(rows, terms)}
      freeOverCents={terms.freeOverCents}
      placing={placing}
      draft={draft}
      onSetQty={onSetQty}
      onCheckout={onCheckout}
    />
  );
}

describe("CartSheet", () => {
  test("the cart cannot change while checkout holds it", () => {
    const onSetQty = mock(() => {});
    render(<Sheet rows={[{ product: product("fig", 1900, 5), qty: 2 }]} placing onSetQty={onSetQty} onCheckout={async () => null} />);
    for (const name of ["Remove one Fig", "Add one Fig", "Remove"]) {
      const button = screen.getByRole("button", { name });
      expect(button.hasAttribute("disabled")).toBe(true);
      fireEvent.click(button);
    }
    expect(onSetQty).not.toHaveBeenCalled();
  });

  test("keeps the checkout fields and error when the cart empties while the order is placed", async () => {
    const entries = [{ product: product("fig", 1900, 5), qty: 1 }];
    let answer: (value: string | null) => void = () => {};
    const onCheckout = mock(() => new Promise<string | null>((resolve) => (answer = resolve)));
    const sheet = (rows: typeof entries) => <Sheet rows={rows} onCheckout={onCheckout} />;
    const view = render(sheet(entries));
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: "Ana" } });
    fireEvent.change(screen.getByLabelText("Email"), { target: { value: "ana@example.com" } });
    fireEvent.click(screen.getByRole("button", { name: /Check out/ }));
    await waitFor(() => expect(onCheckout).toHaveBeenCalledTimes(1));

    // The held stock empties the live cart, then the checkout fails and the stock comes back.
    view.rerender(sheet([]));
    answer("Could not place the order. Check your details.");
    expect(await screen.findByText("Could not place the order. Check your details.")).toBeDefined();
    view.rerender(sheet(entries));
    expect((screen.getByLabelText("Name") as HTMLInputElement).value).toBe("Ana");
    expect(screen.getByText("Could not place the order. Check your details.")).toBeDefined();
  });
});

describe("CheckoutForm", () => {
  const totals = cartTotals([{ product: product("fig", 1900, 5), qty: 1 }], terms);

  test("asks for a name and an email before it submits", async () => {
    const onSubmit = mock(async () => null);
    render(<CheckoutForm totals={totals} placing={false} onSubmit={onSubmit} />);
    fireEvent.click(screen.getByRole("button", { name: /Check out/ }));
    expect(await screen.findByText("Enter your name and email.")).toBeDefined();
    expect(onSubmit).not.toHaveBeenCalled();
  });

  test("sends the details and shows the error it gets back", async () => {
    const onSubmit = mock(async (_: { name: string; email: string }) => "Sold out before checkout: Fig.");
    render(<CheckoutForm totals={totals} placing={false} onSubmit={onSubmit} />);
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: " Ana " } });
    fireEvent.change(screen.getByLabelText("Email"), { target: { value: "ana@example.com" } });
    fireEvent.click(screen.getByRole("button", { name: /Check out/ }));
    await waitFor(() => expect(onSubmit).toHaveBeenCalledTimes(1));
    expect(onSubmit.mock.calls[0][0]).toEqual({ name: "Ana", email: "ana@example.com" });
    expect(await screen.findByText("Sold out before checkout: Fig.")).toBeDefined();
  });
});

const order = (id: string, status: string, qty = 1): OrderRow => ({
  id,
  orderGroupId: `g-${id}`,
  productSlug: "fig",
  productName: "Fig",
  qty,
  unitPriceCents: 2000,
  customerName: `Customer ${id}`,
  customerEmail: `${id}@example.com`,
  status,
  createdAt: "2026-09-29T12:00:00.000Z",
});

const orders = [order("a", "paid", 2), order("b", "reserved"), order("c", "pending"), order("d", "fulfilled"), order("e", "cancelled", 3)];

describe("orders view", () => {
  test("each tab holds its statuses", () => {
    expect(tabStatuses("open")).toEqual(["paid", "reserved"]);
    expect(tabStatuses("pending")).toEqual(["pending"]);
    expect(tabStatuses("fulfilled")).toEqual(["fulfilled"]);
    expect(tabStatuses("cancelled")).toEqual(["cancelled"]);
  });

  test("paid, reserved and fulfilled orders are sales", () => {
    expect(orders.filter((o) => isSale(o.status)).map((o) => o.id)).toEqual(["a", "b", "d"]);
  });
});

describe("OrderTabs", () => {
  const props = {
    counts: { open: 1200, pending: 0, fulfilled: 1, cancelled: 1 },
    loadingMore: false,
    onShowMore: () => {},
    onValueChange: () => {},
    busyIds: new Set<string>(),
    onOpen: () => {},
    onFulfill: () => {},
    onCancel: () => {},
  };

  test("shows the counts from the server and offers Show more while more rows exist", () => {
    const onShowMore = mock(() => {});
    render(<OrderTabs {...props} value="open" rows={orders.slice(0, 2)} hasMore onShowMore={onShowMore} />);
    expect(screen.getByRole("tab", { name: /To fulfill\s*1,200/ })).toBeDefined();
    fireEvent.click(screen.getByRole("button", { name: "Show more" }));
    expect(onShowMore).toHaveBeenCalledTimes(1);
    cleanup();

    render(<OrderTabs {...props} value="pending" rows={[]} hasMore={false} />);
    expect(screen.getByText("No orders in Awaiting payment")).toBeDefined();
    expect(screen.queryByRole("button", { name: "Show more" })).toBeNull();
  });
});

describe("OrderList", () => {
  test("offers Mark fulfilled only for a paid or reserved order", () => {
    const onFulfill = mock((_: OrderRow) => {});
    render(
      <OrderList orders={orders} busyIds={new Set()} onOpen={() => {}} onFulfill={onFulfill} onCancel={() => {}} />,
    );
    const buttons = screen.getAllByRole("button", { name: "Mark fulfilled" });
    expect(buttons).toHaveLength(2);
    fireEvent.click(buttons[1]);
    expect(onFulfill.mock.calls[0][0].id).toBe("b");
  });

  test("disables the row menu's Mark fulfilled and Cancel while a request for the order runs", async () => {
    const onFulfill = mock((_: OrderRow) => {});
    const onCancel = mock((_: OrderRow) => {});
    render(
      <OrderList orders={[orders[0]]} busyIds={new Set(["a"])} onOpen={() => {}} onFulfill={onFulfill} onCancel={onCancel} />,
    );
    fireEvent.click(screen.getByRole("button", { name: "Actions for 2× Fig for Customer a" }));
    for (const name of ["Mark fulfilled", "Cancel order"]) {
      const item = await screen.findByRole("menuitem", { name });
      expect(item.getAttribute("aria-disabled")).toBe("true");
      fireEvent.click(item);
    }
    expect(onFulfill).not.toHaveBeenCalled();
    expect(onCancel).not.toHaveBeenCalled();
  });
});

describe("CancelOrderDialog", () => {
  test("a request for one order does not lock or close the dialog for another", async () => {
    const onOpenChange = mock((_: boolean) => {});
    let finish: () => void = () => {};
    const onCancel = mock(() => new Promise<void>((resolve) => (finish = resolve)));
    const view = render(<CancelOrderDialog order={orders[0]} onOpenChange={onOpenChange} onCancel={onCancel} />);
    fireEvent.click(screen.getByRole("button", { name: "Cancel order" }));
    await waitFor(() => expect(onCancel).toHaveBeenCalledTimes(1));
    // The list reloads first and the first order leaves it. The owner opens another.
    view.rerender(<CancelOrderDialog order={{ ...orders[0], id: "other" }} onOpenChange={onOpenChange} onCancel={onCancel} />);
    expect(screen.getByRole("button", { name: "Cancel order" }).hasAttribute("disabled")).toBe(false);
    finish();
    await new Promise((r) => setTimeout(r, 20));
    expect(onOpenChange).not.toHaveBeenCalled();
  });

  test("Escape does not close the dialog while the cancel runs", async () => {
    const onOpenChange = mock((_: boolean) => {});
    let finish: () => void = () => {};
    const onCancel = mock(() => new Promise<void>((resolve) => (finish = resolve)));
    render(<CancelOrderDialog order={orders[0]} onOpenChange={onOpenChange} onCancel={onCancel} />);
    fireEvent.click(screen.getByRole("button", { name: "Cancel order" }));
    await waitFor(() => expect(onCancel).toHaveBeenCalledTimes(1));
    fireEvent.keyDown(screen.getByRole("alertdialog"), { key: "Escape" });
    fireEvent.keyDown(document, { key: "Escape" });
    expect(onOpenChange).not.toHaveBeenCalled();
    finish();
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
  });
});

describe("parseUnits", () => {
  test("reads digits only", () => {
    expect(parseUnits(" 12 ")).toBe(12);
    for (const bad of ["", "1,5", "1.5", "1e2", "0x10", "-3", "12a"]) expect(parseUnits(bad)).toBeNull();
  });
});

describe("RestockDialog", () => {
  const fig = product("fig", 3200, 4);

  test("a restock of one product does not lock or close the dialog for another", async () => {
    const onOpenChange = mock((_: boolean) => {});
    let finish: () => void = () => {};
    const onRestock = mock(() => new Promise<void>((resolve) => (finish = resolve)));
    const view = render(<RestockDialog product={fig} onOpenChange={onOpenChange} onRestock={onRestock} />);
    fireEvent.click(screen.getByRole("button", { name: "Add stock" }));
    await waitFor(() => expect(onRestock).toHaveBeenCalledTimes(1));
    view.rerender(<RestockDialog product={product("pear", 2800, 2)} onOpenChange={onOpenChange} onRestock={onRestock} />);
    expect(screen.getByRole("button", { name: "Add stock" }).hasAttribute("disabled")).toBe(false);
    finish();
    await new Promise((r) => setTimeout(r, 20));
    expect(onOpenChange).not.toHaveBeenCalled();
  });

  test("a product stays locked while its restock runs, after another product's restock starts", async () => {
    const finishes: Array<() => void> = [];
    const onRestock = mock(() => new Promise<void>((resolve) => finishes.push(resolve)));
    const pear = product("pear", 2800, 2);
    const view = render(<RestockDialog product={fig} onOpenChange={() => {}} onRestock={onRestock} />);
    fireEvent.click(screen.getByRole("button", { name: "Add stock" }));
    await waitFor(() => expect(onRestock).toHaveBeenCalledTimes(1));
    // The owner opens another product and restocks it too.
    view.rerender(<RestockDialog product={pear} onOpenChange={() => {}} onRestock={onRestock} />);
    fireEvent.click(screen.getByRole("button", { name: "Add stock" }));
    await waitFor(() => expect(onRestock).toHaveBeenCalledTimes(2));
    // Back on the first product, its request still runs.
    view.rerender(<RestockDialog product={fig} onOpenChange={() => {}} onRestock={onRestock} />);
    expect(screen.getByRole("button", { name: "Adding…" }).hasAttribute("disabled")).toBe(true);
    fireEvent.submit(screen.getByRole("button", { name: "Adding…" }).closest("form")!);
    expect(onRestock).toHaveBeenCalledTimes(2);
    for (const finish of finishes) finish();
    expect(await screen.findByRole("button", { name: "Add stock" })).toBeDefined();
  });

  test("refuses a count that is not a whole number", () => {
    const onRestock = mock(async () => {});
    render(<RestockDialog product={fig} onOpenChange={() => {}} onRestock={onRestock} />);
    fireEvent.change(screen.getByLabelText("Units to add"), { target: { value: "1,5" } });
    fireEvent.click(screen.getByRole("button", { name: "Add stock" }));
    expect(screen.getByText("Enter a whole number from 1 to 1000.")).toBeDefined();
    expect(onRestock).not.toHaveBeenCalled();
  });

  test("follows the live stock and keeps the typed amount", () => {
    const view = render(<RestockDialog product={fig} onOpenChange={() => {}} onRestock={async () => {}} />);
    fireEvent.change(screen.getByLabelText("Units to add"), { target: { value: "7" } });
    expect(screen.getByText("New stock: 11")).toBeDefined();
    // A shopper buys 3 while the dialog is open: the same product, a new row.
    view.rerender(<RestockDialog product={{ ...fig, stock: 1 }} onOpenChange={() => {}} onRestock={async () => {}} />);
    expect((screen.getByLabelText("Units to add") as HTMLInputElement).value).toBe("7");
    expect(screen.getByText("New stock: 8")).toBeDefined();
  });

  test("Escape does not close the dialog while the restock runs", async () => {
    const onOpenChange = mock((_: boolean) => {});
    let finish: () => void = () => {};
    const onRestock = mock(() => new Promise<void>((resolve) => (finish = resolve)));
    render(<RestockDialog product={fig} onOpenChange={onOpenChange} onRestock={onRestock} />);
    fireEvent.click(screen.getByRole("button", { name: "Add stock" }));
    await waitFor(() => expect(onRestock).toHaveBeenCalledTimes(1));
    fireEvent.keyDown(screen.getByRole("dialog"), { key: "Escape" });
    fireEvent.keyDown(document, { key: "Escape" });
    expect(onOpenChange).not.toHaveBeenCalled();
    finish();
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
  });

  test("closes when the restock succeeds and stays open when it fails", async () => {
    const onOpenChange = mock((_: boolean) => {});
    const ok = mock(async () => {});
    render(<RestockDialog product={fig} onOpenChange={onOpenChange} onRestock={ok} />);
    fireEvent.click(screen.getByRole("button", { name: "Add stock" }));
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
    expect(ok.mock.calls[0]).toEqual([fig, 10]);
    cleanup();

    const closed = mock((_: boolean) => {});
    const failing = mock(async () => {
      throw new Error("no");
    });
    render(<RestockDialog product={fig} onOpenChange={closed} onRestock={failing} />);
    fireEvent.click(screen.getByRole("button", { name: "Add stock" }));
    await waitFor(() => expect(failing).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(screen.getByRole("button", { name: "Add stock" }).hasAttribute("disabled")).toBe(false));
    expect(closed).not.toHaveBeenCalled();
  });
});
