import type { ReactNode } from "react";
import { Card, CardContent } from "@/components/ui/card";
import { StockLevel } from "@/components/stock-level";
import { money, type Product } from "@/lib/stock";

/** The figures of one product: level, reorder point, cost, price and value. */
export function ProductFacts({ product, quantity }: { product: Product; quantity: number }) {
  return (
    <Card size="sm">
      <CardContent>
        <dl className="grid grid-cols-2 gap-x-6 gap-y-4 sm:grid-cols-5">
          <Fact label="On hand">
            <StockLevel
              quantity={quantity}
              reorderPoint={product.reorderPoint}
              className="justify-start [&>span:last-child]:min-w-0 [&>span:last-child]:text-left"
            />
          </Fact>
          <Fact label="Reorder at">
            <span className="tabular">{product.reorderPoint || "—"}</span>
          </Fact>
          <Fact label="Unit cost">{money(product.unitCostCents)}</Fact>
          <Fact label="Unit price">{money(product.unitPriceCents)}</Fact>
          <Fact label="Stock value">
            {money(Math.max(0, quantity) * (Number(product.unitCostCents) || 0))}
          </Fact>
        </dl>
      </CardContent>
    </Card>
  );
}

function Fact({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="min-w-0">
      <dt className="text-xs font-medium text-muted-foreground">{label}</dt>
      <dd className="tabular mt-1 truncate text-sm font-medium">{children}</dd>
    </div>
  );
}
