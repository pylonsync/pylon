"use client";

import {
  Combobox,
  ComboboxContent,
  ComboboxEmpty,
  ComboboxInput,
  ComboboxItem,
  ComboboxList,
} from "@/components/ui/combobox";

export interface PickerProduct {
  id: string;
  sku: string;
  name: string;
}

/**
 * Find a product by name or SKU and choose it. The value is the product id,
 * or "" for none. The input `id` lets a `FieldLabel` name it.
 */
export function ProductPicker({
  id,
  products,
  value,
  onValueChange,
  invalid,
}: {
  id?: string;
  products: PickerProduct[];
  value: string;
  onValueChange: (productId: string) => void;
  invalid?: boolean;
}) {
  const label = (productId: string) => {
    const product = products.find((p) => p.id === productId);
    return product ? `${product.sku} · ${product.name}` : "";
  };
  return (
    <Combobox<string>
      value={value === "" ? null : value}
      onValueChange={(next) => onValueChange(next ?? "")}
      itemToLabel={label}
      autoHighlight
    >
      <ComboboxInput
        id={id}
        className="w-full"
        placeholder="Search by name or SKU"
        aria-invalid={invalid || undefined}
      />
      <ComboboxContent>
        <ComboboxEmpty>No product matches.</ComboboxEmpty>
        <ComboboxList>
          {products.map((product) => (
            <ComboboxItem
              key={product.id}
              value={product.id}
              label={label(product.id)}
              keywords={[product.sku]}
            >
              <span className="w-16 shrink-0 font-mono text-xs text-muted-foreground">
                {product.sku}
              </span>
              <span className="truncate">{product.name}</span>
            </ComboboxItem>
          ))}
        </ComboboxList>
      </ComboboxContent>
    </Combobox>
  );
}
