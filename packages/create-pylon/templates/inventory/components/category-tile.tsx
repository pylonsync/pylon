import type { ReactNode } from "react";
import { Coffee, Leaf, Milk, Package, Shirt, Wrench } from "lucide-react";
import { cn } from "@/lib/utils";

// Icon per seeded category. An unknown category gets a box, so a new category
// works without touching this file.
const ICONS: Record<string, ReactNode> = {
  Coffee: <Coffee />,
  Tea: <Leaf />,
  "Dairy & Alternatives": <Milk />,
  Equipment: <Wrench />,
  Merch: <Shirt />,
  Packaging: <Package />,
};

/** A small square that marks a product's category in dense lists. */
export function CategoryTile({
  category,
  className,
}: {
  category: string | null | undefined;
  className?: string;
}) {
  const name = category ?? "";
  return (
    <span
      aria-hidden="true"
      title={name || undefined}
      className={cn(
        "inline-flex size-7 shrink-0 items-center justify-center rounded-md bg-muted text-muted-foreground shadow-[inset_0_0_0_1px_var(--color-border)] [&_svg]:size-3.5",
        className,
      )}
    >
      {Object.hasOwn(ICONS, name) ? ICONS[name] : <Package />}
    </span>
  );
}
