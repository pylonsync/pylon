"use client";

import { ShoppingBag } from "lucide-react";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Progress } from "@/components/ui/progress";
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from "@/components/ui/sheet";
import { EmptyState } from "@/components/empty-state";
import { formatPrice, type CartEntry, type CartTotals } from "@/lib/shop";
import { CartLine } from "./cart-line";
import { CheckoutForm, type CheckoutDraft } from "./checkout-form";

/**
 * The cart, in a sheet from the right. On a phone the sheet fills the screen.
 * The nav cart button opens it through lib/cart-store.ts.
 */
export function CartSheet({
  open,
  onOpenChange,
  entries,
  totals,
  freeOverCents,
  placing,
  draft,
  onSetQty,
  onCheckout,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  entries: CartEntry[];
  totals: CartTotals;
  freeOverCents: number;
  placing: boolean;
  /**
   * The checkout fields and error. The caller keeps them: live stock can
   * empty the cart while an order is placed, and the answer still has a
   * place to show.
   */
  draft: CheckoutDraft;
  onSetQty: (slug: string, qty: number) => void;
  onCheckout: (details: { name: string; email: string }) => Promise<string | null>;
}) {
  return (
    <Sheet open={open} onOpenChange={onOpenChange}>
      <SheetContent className="w-full gap-0 bg-background sm:max-w-[460px]">
        <SheetHeader className="h-20 justify-center px-6 sm:px-8">
          <SheetTitle className="font-display text-[1.75rem] font-light tracking-[-0.01em]">
            Cart <span className="tabular-nums text-muted-foreground">{totals.count}</span>
          </SheetTitle>
          <SheetDescription className="sr-only">The products in your cart and the checkout.</SheetDescription>
        </SheetHeader>

        {entries.length === 0 ? (
          <>
            {draft.error ? (
              <Alert variant="destructive" className="mx-6 w-auto sm:mx-8">
                <AlertDescription>{draft.error}</AlertDescription>
              </Alert>
            ) : null}
            <EmptyState
              icon={<ShoppingBag />}
              title="Your cart is empty"
              description="Add a product from the shelf."
              className="flex-1"
              action={
                <Button variant="outline" className="h-11 rounded-full px-6" onClick={() => onOpenChange(false)}>
                  Back to the shelf
                </Button>
              }
            />
          </>
        ) : (
          <>
            <div className="px-6 pb-5 sm:px-8">
              <p className="text-[13px] text-muted-foreground">
                {totals.remaining > 0 ? (
                  <>
                    Add <span className="font-medium tabular-nums text-foreground">{formatPrice(totals.remaining)}</span>{" "}
                    for free shipping.
                  </>
                ) : (
                  "Your order ships free."
                )}
              </p>
              <Progress
                aria-label="Progress to free shipping"
                value={Math.min(100, (totals.subtotal / freeOverCents) * 100)}
                className="mt-2.5"
              />
            </div>
            <ul className="flex-1 divide-y overflow-y-auto border-t px-6 sm:px-8">
              {entries.map((entry) => (
                <CartLine
                  key={entry.product.slug}
                  entry={entry}
                  disabled={placing}
                  onSetQty={(qty) => onSetQty(entry.product.slug, qty)}
                />
              ))}
            </ul>
            <div className="shrink-0 border-t bg-muted px-6 py-6 sm:px-8">
              <CheckoutForm totals={totals} placing={placing} onSubmit={onCheckout} draft={draft} />
            </div>
          </>
        )}
      </SheetContent>
    </Sheet>
  );
}
