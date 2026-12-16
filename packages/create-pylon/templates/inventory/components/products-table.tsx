import type { ReactNode } from "react";
import { DataTable, type ColumnDef } from "@/components/data-table";
import { CategoryTile } from "@/components/category-tile";
import { StockLevel } from "@/components/stock-level";
import { money, type Product } from "@/lib/stock";

/**
 * The stock list: one row per product with its level and value at cost.
 * `actions` renders the menu at the end of a row.
 */
export function ProductsTable({
  products,
  levels,
  loading,
  empty,
  onOpen,
  actions,
}: {
  products: Product[];
  levels: Map<string, number>;
  loading?: boolean;
  empty: ReactNode;
  onOpen: (product: Product) => void;
  actions: (product: Product) => ReactNode;
}) {
  const level = (id: string) => levels.get(id) ?? 0;
  const columns: ColumnDef<Product>[] = [
    {
      key: "name",
      header: "Product",
      className: "w-[60%] md:w-[34%]",
      cell: (row) => (
        <span className="flex min-w-0 items-center gap-3">
          <CategoryTile category={row.category} />
          <span className="min-w-0">
            <span className="block truncate font-medium">{row.name}</span>
            <span className="block truncate font-mono text-xs text-muted-foreground md:hidden">
              {row.sku}
            </span>
          </span>
        </span>
      ),
    },
    {
      key: "sku",
      header: "SKU",
      hideBelow: "md",
      className: "w-28",
      cell: (row) => <span className="font-mono text-xs text-muted-foreground">{row.sku}</span>,
    },
    {
      key: "category",
      header: "Category",
      hideBelow: "lg",
      cell: (row) => <span className="text-muted-foreground">{row.category ?? "—"}</span>,
    },
    {
      key: "onhand",
      header: "On hand",
      numeric: true,
      className: "w-28 md:w-44",
      cell: (row) => <StockLevel quantity={level(row.id)} reorderPoint={row.reorderPoint} />,
    },
    {
      key: "reorder",
      header: "Reorder at",
      numeric: true,
      hideBelow: "lg",
      className: "w-24",
      cell: (row) => <span className="text-muted-foreground">{row.reorderPoint || "—"}</span>,
    },
    {
      key: "value",
      header: "Value",
      numeric: true,
      hideBelow: "sm",
      className: "w-28",
      cell: (row) => money(Math.max(0, level(row.id)) * (Number(row.unitCostCents) || 0)),
    },
    {
      key: "actions",
      header: "",
      className: "w-14 text-right",
      // DataTable does not open the row for a click on this menu.
      cell: (row) => actions(row),
    },
  ];

  return (
    <DataTable
      rows={products}
      columns={columns}
      loading={loading}
      label="Products"
      onRowClick={onOpen}
      empty={empty}
    />
  );
}
