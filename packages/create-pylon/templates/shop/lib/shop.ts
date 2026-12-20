// Shared shop types. The Order row is what the owner dashboard sees (with PII);
// the client imports only the type, never server code.

import type { PageCursor } from "./key-page";

export interface OrderRow {
  id: string;
  orderGroupId: string;
  productSlug: string;
  productName: string;
  qty: number;
  unitPriceCents: number;
  customerName: string;
  customerEmail: string;
  // "pending" | "paid" | "reserved" | "fulfilled" | "cancelled"
  status: string;
  createdAt: string;
}

// The owner queries return a discriminated result rather than throwing on a
// non-owner (a query has no `ctx.error`; a bare throw becomes a stripped
// HANDLER_ERROR). A non-owner gets `{ authorized: false }` and NO data.
export type OrderPageResult =
  | { authorized: true; tab: OrderTab; rows: OrderRow[]; next: PageCursor | null }
  | { authorized: false };

export type OrderResult = { authorized: true; order: OrderRow | null } | { authorized: false };

export type OrderSummaryResult =
  | {
      authorized: true;
      /** The number of orders in each tab. */
      counts: Record<OrderTab, number>;
      stats: OrderStats;
    }
  | { authorized: false };

/** Rows in one page of the owner list. */
export const ORDER_PAGE = 50;

// One cart line on its way to checkout. The client sends slug + qty; the
// server re-prices from the catalog so the price is never client-trusted.
export interface CheckoutItem {
  slug: string;
  qty: number;
}

// What `checkout` returns to the client.
//   • mode "stripe"   → redirect the browser to `checkoutUrl` (hosted Stripe).
//   • mode "reserved" → no payment processor configured; the order is held and
//                       the owner follows up. Show the confirmation message.
// `soldOut` lists any cart lines that sold out between page-load and checkout
// (they were dropped from the order); the rest still went through.
export type CheckoutResult =
  | { ok: true; mode: "stripe"; checkoutUrl: string; soldOut: string[] }
  | { ok: true; mode: "reserved"; orderGroupId: string; soldOut: string[] }
  | { ok: false; reason: "empty" | "sold_out" | "invalid"; soldOut: string[] };

export function formatPrice(cents: number): string {
  return `$${(cents / 100).toFixed(cents % 100 === 0 ? 0 : 2)}`;
}

// How a product's stock reads on the storefront. "low" at 3 or fewer.
export const LOW_STOCK_AT = 3;

export type StockStatus =
  | { kind: "sold_out"; label: string }
  | { kind: "low"; label: string }
  | { kind: "in_stock"; label: string };

export function stockStatus(stock: number): StockStatus {
  if (stock <= 0) return { kind: "sold_out", label: "Sold out" };
  if (stock <= LOW_STOCK_AT) return { kind: "low", label: stock === 1 ? "Last one" : `Only ${stock} left` };
  return { kind: "in_stock", label: `${stock} in stock` };
}

// Shipping terms: a flat rate, free at or above a subtotal threshold. The cart
// shows these numbers and `checkout` charges them on the Stripe session.
export type ShippingTerms = { flatCents: number; freeOverCents: number };

// Cents still needed to reach free shipping; 0 once the subtotal qualifies.
export function freeShippingRemaining(subtotalCents: number, terms: ShippingTerms): number {
  return Math.max(0, terms.freeOverCents - subtotalCents);
}

export function shippingCents(subtotalCents: number, terms: ShippingTerms): number {
  return freeShippingRemaining(subtotalCents, terms) === 0 ? 0 : terms.flatCents;
}

// A row of the public Product entity, as the storefront and dashboard read it.
export interface ProductRow {
  id: string;
  slug: string;
  name: string;
  priceCents: number;
  description?: string | null;
  image: string;
  stock: number;
}

// One cart line, joined to its live product.
export type CartEntry = { product: ProductRow; qty: number };

export interface CartTotals {
  count: number;
  subtotal: number;
  shipping: number;
  total: number;
  /** Cents still needed for free shipping. 0 when the order ships free. */
  remaining: number;
}

export function cartTotals(entries: CartEntry[], terms: ShippingTerms): CartTotals {
  const subtotal = entries.reduce((sum, e) => sum + e.product.priceCents * e.qty, 0);
  const shipping = shippingCents(subtotal, terms);
  return {
    count: entries.reduce((sum, e) => sum + e.qty, 0),
    subtotal,
    shipping,
    total: subtotal + shipping,
    remaining: freeShippingRemaining(subtotal, terms),
  };
}

// The owner dashboard's order tabs. A sale is paid, reserved, or fulfilled;
// "pending" is an unpaid Stripe checkout that still holds its stock.
export const ORDER_TABS = [
  { value: "open", label: "To fulfill", statuses: ["paid", "reserved"] },
  { value: "pending", label: "Awaiting payment", statuses: ["pending"] },
  { value: "fulfilled", label: "Fulfilled", statuses: ["fulfilled"] },
  { value: "cancelled", label: "Cancelled", statuses: ["cancelled"] },
] as const;

export type OrderTab = (typeof ORDER_TABS)[number]["value"];

/** The statuses of the orders in a tab. */
export function tabStatuses(tab: OrderTab): string[] {
  return [...(ORDER_TABS.find((t) => t.value === tab)?.statuses ?? [])];
}

export interface OrderStats {
  toFulfill: number;
  unitsSold: number;
  revenueCents: number;
}

/** The statuses of a sale: these orders count toward units sold and revenue. */
export const SALE_STATUSES = ["paid", "reserved", "fulfilled"] as const;

/** A paid, reserved or fulfilled order counts toward units sold and revenue. */
export function isSale(status: string): boolean {
  return (SALE_STATUSES as readonly string[]).includes(status);
}

// A paid or reserved order is waiting to ship.
export function canFulfill(status: string): boolean {
  return status === "paid" || status === "reserved";
}

// Any order that is not cancelled can be cancelled; its units go back on the shelf.
export function canCancel(status: string): boolean {
  return status !== "cancelled";
}

/**
 * Read a typed count of units: digits only, such as "12". Returns null for
 * anything else. "1,5", "1e2" or "0x10" is refused, so a typo cannot become
 * a different count.
 */
export function parseUnits(input: string): number | null {
  const text = input.trim();
  if (!/^\d{1,9}$/.test(text)) return null;
  return Number(text);
}
