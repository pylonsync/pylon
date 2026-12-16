"use client";

import { ShoppingBag } from "lucide-react";
import { Button } from "@/components/ui/button";
import { cart, countItems, useCart } from "@/lib/cart-store";
import { cn } from "@/lib/utils";

// The nav cart button. Reads the shared cart store so the count matches the
// grid, and opens the cart sheet rendered by the shop island. The count
// re-mounts on change, which replays its pop-in animation.
export function CartButton() {
  const { lines } = useCart();
  const count = countItems(lines);
  return (
    <Button
      variant="ghost"
      onClick={cart.open}
      aria-label={count === 1 ? "Cart, 1 item" : `Cart, ${count} items`}
      className="h-10 gap-2 rounded-full pr-1 pl-3 text-[14px]"
    >
      <ShoppingBag className="size-[18px]" strokeWidth={1.25} />
      <span className="max-sm:hidden">Cart</span>
      <span
        key={count}
        className={cn(
          "inline-flex h-6 min-w-6 items-center justify-center rounded-full px-1.5 text-[12px] font-medium tabular-nums",
          count > 0 ? "animate-in zoom-in-50 bg-ink text-warm-white duration-300" : "border text-muted-foreground",
        )}
      >
        {count}
      </span>
    </Button>
  );
}
