import { Button } from "@/components/ui/button";
import { formatPrice, type CartEntry } from "@/lib/shop";
import { ProductPhoto } from "./product-photo";
import { QtyStepper } from "./qty-stepper";

/** One product in the cart: photo, line price, quantity, and Remove. */
export function CartLine({
  entry,
  onSetQty,
  disabled = false,
}: {
  entry: CartEntry;
  onSetQty: (qty: number) => void;
  /** True while checkout holds the cart. */
  disabled?: boolean;
}) {
  const { product, qty } = entry;
  return (
    <li className="flex gap-4 py-5">
      <div className="h-[100px] w-20 shrink-0 overflow-hidden bg-stone">
        <ProductPhoto image={product.image} name="" className="size-full object-cover" />
      </div>
      <div className="flex min-w-0 flex-1 flex-col">
        <div className="flex items-baseline justify-between gap-3">
          <span className="truncate font-display text-[1.1875rem]">{product.name}</span>
          <span className="shrink-0 text-[14px] font-medium tabular-nums">{formatPrice(product.priceCents * qty)}</span>
        </div>
        <span className="mt-0.5 text-[12.5px] text-muted-foreground">{formatPrice(product.priceCents)} each</span>
        <div className="mt-auto flex items-center justify-between pt-3">
          <QtyStepper
            small
            qty={qty}
            max={product.stock}
            label={product.name}
            disabled={disabled}
            onDec={() => onSetQty(qty - 1)}
            onInc={() => onSetQty(qty + 1)}
          />
          <Button variant="link" size="sm" className="text-muted-foreground" disabled={disabled} onClick={() => onSetQty(0)}>
            Remove
          </Button>
        </div>
      </div>
    </li>
  );
}
