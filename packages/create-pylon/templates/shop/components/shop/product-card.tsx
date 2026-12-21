"use client";

import { Plus } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { formatPrice, type ProductRow } from "@/lib/shop";
import { cn } from "@/lib/utils";
import { ProductPhoto } from "./product-photo";
import { QtyStepper } from "./qty-stepper";
import { StockLine } from "./stock-line";

export const FEATURED_CELL = "sm:col-span-2 lg:row-span-2";
export const FEATURED_PHOTO = "aspect-[4/5] sm:aspect-[5/4] lg:aspect-auto lg:min-h-[480px] lg:flex-1";

/** One product on the shelf: photo, name, price, live stock, and the cart control. */
export function ProductCard({
  product,
  size,
  qty,
  featured,
  onAdd,
  onSet,
}: {
  product: ProductRow;
  /** A size line from lib/site.config.ts, such as "8 oz". */
  size?: string;
  /** How many of this product are in the cart. */
  qty: number;
  featured?: boolean;
  onAdd: () => void;
  onSet: (qty: number) => void;
}) {
  const soldOut = product.stock <= 0;
  return (
    <article className={cn("group flex flex-col", featured && FEATURED_CELL)}>
      <div className={cn("relative overflow-hidden bg-stone", featured ? FEATURED_PHOTO : "aspect-[4/5]")}>
        <ProductPhoto
          image={product.image}
          name={product.name}
          className={cn(
            "size-full object-cover transition-[transform,opacity,filter] duration-[1400ms] ease-out-quint group-hover:scale-[1.035]",
            soldOut && "opacity-60 grayscale-[0.6]",
          )}
        />
        {soldOut ? (
          <Badge variant="secondary" className="absolute top-4 left-4 bg-warm-white/90 text-ink">
            Sold out
          </Badge>
        ) : null}
      </div>

      <div className="mt-5 flex items-baseline justify-between gap-4">
        <h3
          className={cn(
            "font-display leading-tight tracking-[-0.01em] text-ink",
            featured ? "text-[2rem] sm:text-[2.25rem]" : "text-[1.375rem]",
          )}
        >
          {product.name}
        </h3>
        <span className="shrink-0 text-[15px] font-medium tabular-nums text-ink">{formatPrice(product.priceCents)}</span>
      </div>
      {product.description ? (
        <p className="mt-1.5 max-w-[38ch] text-[14px] leading-relaxed text-ink-2">{product.description}</p>
      ) : null}
      {size ? <p className="mt-1 text-[13px] text-ink-2/75">{size}</p> : null}

      <div className="mt-auto flex min-h-15 items-center justify-between gap-4 pt-5">
        <StockLine stock={product.stock} />
        {qty > 0 ? (
          <QtyStepper
            qty={qty}
            max={product.stock}
            label={product.name}
            onDec={() => onSet(qty - 1)}
            onInc={onAdd}
          />
        ) : soldOut ? null : (
          <Button variant="outline" className="h-10 shrink-0 rounded-full px-5 text-[13.5px]" onClick={onAdd}>
            <Plus />
            Add to cart
          </Button>
        )}
      </div>
    </article>
  );
}
