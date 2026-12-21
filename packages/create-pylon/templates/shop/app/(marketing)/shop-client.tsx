"use client";

import { useEffect, useMemo, useState } from "react";
import { db, callFn, useRouter } from "@pylonsync/react";
import { EnsureGuest } from "@pylonsync/client";
import { siteConfig, productBySlug } from "@/lib/site.config";
import { cartTotals, LOW_STOCK_AT, type CartEntry, type CheckoutResult, type ProductRow } from "@/lib/shop";
import { cart, useCart, type CartLines } from "@/lib/cart-store";
import { publishShelf } from "@/lib/shelf-store";
import { ProductCard } from "@/components/shop/product-card";
import { ProductGrid, ProductGridSkeleton } from "@/components/shop/product-grid";
import { CartSheet } from "@/components/shop/cart-sheet";
import { useCheckoutDraft } from "@/components/shop/checkout-form";

// The storefront, and the realtime part of this template. The grid subscribes
// to the public Product entity with `db.useQuery`, so every card's stock
// ("Only 2 left") ticks down, and flips to "Sold out", for everyone with the
// page open when someone checks out. Shopping is a normal cart: add items, then
// check out (name + email). The `checkout` action holds stock under a
// per-product lock (so the cart can't oversell) and, when Stripe is configured,
// hands the browser off to a hosted Stripe Checkout page; otherwise it records
// a reserved order and the shopper lands on /success.
//
// Cart contents live in lib/cart-store.ts so the nav's cart button (a separate
// client island) shows the same count and can open the cart sheet rendered
// here. Shelf totals go to lib/shelf-store.ts for the hero's live count.
//
// Wrapped in <EnsureGuest> so the sync connection is established for anonymous
// visitors. The guest session holds no PII and can't read the Order table; the
// grid only ever reads the public catalog + stock.
export function ShopGrid() {
  return (
    <EnsureGuest fallback={<ProductGridSkeleton />}>
      <Shop />
    </EnsureGuest>
  );
}

function Shop() {
  const router = useRouter();
  const { data: products, loading } = db.useQuery<ProductRow>("Product");
  const { lines, open } = useCart();
  const [placing, setPlacing] = useState(false);
  // The cart as it was when checkout started. Holding the stock empties the
  // live cart when it takes the last units, so the sheet shows this copy
  // until the checkout answers.
  const [held, setHeld] = useState<CartEntry[] | null>(null);
  const draft = useCheckoutDraft();

  // Seed the catalog from config on first visit (idempotent server-side).
  useEffect(() => {
    // A visitor has nothing to do about a failed seed, so it goes to the
    // console for the developer.
    void callFn("seedProducts", {}).catch((err: unknown) => console.warn("seedProducts failed", err));
  }, []);

  useEffect(() => {
    if (products.length > 0) publishShelf(products.map((p) => p.stock), LOW_STOCK_AT);
  }, [products]);

  const bySlug = useMemo(() => new Map(products.map((p) => [p.slug, p])), [products]);
  const ordered = useMemo(() => {
    const idx = new Map(siteConfig.products.items.map((p, i) => [p.slug, i]));
    return [...products].sort((a, b) => (idx.get(a.slug) ?? 99) - (idx.get(b.slug) ?? 99));
  }, [products]);

  // A change the shopper makes to the cart. It waits while checkout holds the
  // cart, and it clears the last checkout error, which was about the old cart.
  function setQty(slug: string, qty: number) {
    if (placing) return;
    draft.setError(null);
    const stock = bySlug.get(slug)?.stock ?? 0;
    const clamped = Math.max(0, Math.min(qty, stock));
    cart.setLines((c: CartLines) => {
      const next = { ...c };
      if (clamped <= 0) delete next[slug];
      else next[slug] = clamped;
      return next;
    });
  }

  // Cart entries that still reference a real product, clamped to live stock.
  const entries = Object.entries(lines)
    .map(([slug, qty]) => {
      const p = bySlug.get(slug);
      return p ? { product: p, qty: Math.min(qty, p.stock) } : null;
    })
    .filter((x): x is CartEntry => !!x && x.qty > 0);
  const terms = siteConfig.checkout.shipping;

  // Places the order. Returns an error message for the form, or null when the
  // browser moves on to Stripe or to /success.
  async function checkout(details: { name: string; email: string }): Promise<string | null> {
    if (placing) return null;
    setPlacing(true);
    setHeld(entries);
    const settle = () => {
      setPlacing(false);
      setHeld(null);
    };

    const origin = window.location.origin;
    let res: CheckoutResult;
    try {
      res = await callFn<CheckoutResult>("checkout", {
        items: entries.map((it) => ({ slug: it.product.slug, qty: it.qty })),
        customerName: details.name,
        customerEmail: details.email,
        successUrl: `${origin}/success`,
        cancelUrl: `${origin}/#shop`,
      });
    } catch (err) {
      settle();
      return err instanceof Error ? err.message : "Checkout failed. Try again.";
    }

    if (res.ok && res.mode === "stripe") {
      // Hand off to Stripe's hosted checkout. The button stays busy while the
      // browser navigates away. Stock is already held; the webhook settles it.
      window.location.href = res.checkoutUrl;
      return null;
    }

    if (res.ok && res.mode === "reserved") {
      // No payment processor configured: the order is held for the owner.
      // Empty the cart and show the confirmation page.
      const sold = res.soldOut;
      cart.setLines(() => ({}));
      cart.close();
      settle();
      const qs = new URLSearchParams({ order: "reserved" });
      if (sold.length > 0) qs.set("sold", sold.join(","));
      router.push(`/success?${qs.toString()}`);
      return null;
    }

    settle();
    if (res.reason === "sold_out") {
      return `Sold out before checkout: ${res.soldOut.join(", ") || "those items"}. Nothing was ordered.`;
    }
    if (res.reason === "empty") return "Your cart is empty.";
    return "Could not place the order. Check your details.";
  }

  if (loading && products.length === 0) return <ProductGridSkeleton />;

  return (
    <>
      <ProductGrid>
        {ordered.map((p, i) => (
          <ProductCard
            key={p.id}
            featured={i === 0}
            product={p}
            size={productBySlug(p.slug)?.size}
            qty={lines[p.slug] ?? 0}
            onAdd={() => setQty(p.slug, (lines[p.slug] ?? 0) + 1)}
            onSet={(q) => setQty(p.slug, q)}
          />
        ))}
      </ProductGrid>

      <CartSheet
        open={open}
        onOpenChange={(next) => (next ? cart.open() : cart.close())}
        entries={held ?? entries}
        totals={cartTotals(held ?? entries, terms)}
        freeOverCents={terms.freeOverCents}
        placing={placing}
        draft={draft}
        onSetQty={setQty}
        onCheckout={checkout}
      />
    </>
  );
}
