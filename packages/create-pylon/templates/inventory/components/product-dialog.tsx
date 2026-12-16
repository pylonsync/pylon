"use client";

import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { ProductForm, type ProductDraft } from "@/components/product-form";
import type { Product } from "@/lib/stock";

export type { ProductDraft };

/**
 * A new product, or an edit of `product`, in a dialog. The form unmounts when
 * the dialog closes, so each open starts from the saved values.
 */
export function ProductDialog({
  open,
  product,
  onOpenChange,
  onSave,
}: {
  open: boolean;
  /** The product to edit. Omit it for a new product. */
  product?: Product;
  onOpenChange: (open: boolean) => void;
  /** Every field for a new product; only the changed fields for an edit. */
  onSave: (draft: Partial<ProductDraft>) => void | Promise<void>;
}) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>{product ? "Edit product" : "New product"}</DialogTitle>
          <DialogDescription>
            {product
              ? "Stock does not change here. Record a movement to change the level."
              : "The product starts with 0 on hand. Record a movement to add stock."}
          </DialogDescription>
        </DialogHeader>
        {open ? (
          <ProductForm
            // A different product gets a fresh form, with its own values.
            key={product?.id ?? "new"}
            product={product}
            submitLabel={product ? "Save changes" : "Create product"}
            onCancel={() => onOpenChange(false)}
            onSubmit={async (draft) => {
              await onSave(draft);
              onOpenChange(false);
            }}
          />
        ) : null}
      </DialogContent>
    </Dialog>
  );
}
