"use client";

import { PackagePlus } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Card, CardHeader, CardTitle } from "@/components/ui/card";
import { Item, ItemActions, ItemContent, ItemDescription, ItemTitle } from "@/components/ui/item";
import { formatPrice, LOW_STOCK_AT, type ProductRow } from "@/lib/shop";
import { cn } from "@/lib/utils";

/** Every product with its live stock and an Add stock button. */
export function StockList({
  products,
  onRestock,
}: {
  products: ProductRow[];
  onRestock: (product: ProductRow) => void;
}) {
  const sorted = [...products].sort((a, b) => a.name.localeCompare(b.name));
  return (
    <Card className="gap-0 py-0">
      <CardHeader className="border-b py-3">
        <CardTitle>Stock</CardTitle>
      </CardHeader>
      <div className="divide-y">
        {sorted.map((p) => (
          <Item key={p.id} size="sm" className="rounded-none px-4">
            <ItemContent className="min-w-0">
              <ItemTitle className="truncate">{p.name}</ItemTitle>
              <ItemDescription>{formatPrice(p.priceCents)}</ItemDescription>
            </ItemContent>
            <ItemActions>
              <span
                className={cn(
                  "text-[13px] tabular-nums",
                  p.stock <= 0 ? "text-muted-foreground" : p.stock <= LOW_STOCK_AT ? "font-semibold" : "",
                )}
              >
                {p.stock <= 0 ? "Sold out" : `${p.stock} in stock`}
              </span>
              <Button variant="outline" size="sm" aria-label={`Add stock to ${p.name}`} onClick={() => onRestock(p)}>
                <PackagePlus />
                <span className="max-sm:hidden">Add stock</span>
              </Button>
            </ItemActions>
          </Item>
        ))}
      </div>
    </Card>
  );
}
