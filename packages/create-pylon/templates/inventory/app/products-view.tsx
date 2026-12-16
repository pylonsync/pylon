"use client";

import { useEffect, useState } from "react";
import { callFn, db, useRouter } from "@pylonsync/react";
import { ArrowLeftRight, Boxes, Plus } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Kbd } from "@/components/ui/kbd";
import { toast } from "@/components/ui/toast";
import { reportFailure } from "@/lib/report-failure";
import { PageHeader } from "@/components/page-header";
import { EmptyState } from "@/components/empty-state";
import { FilterTabs } from "@/components/filter-tabs";
import { SummaryBar } from "@/components/summary-bar";
import { ProductsTable } from "@/components/products-table";
import { ProductActions } from "@/components/product-actions";
import { ProductDialog, type ProductDraft } from "@/components/product-dialog";
import { RequireAuth } from "@/components/require-auth";
import { STOCK_TABS, inStockTab, stockState, stockTabCounts, type Product } from "@/lib/stock";
import { Workspace, type WorkspaceData } from "./workspace";

/** The tabs over the stock list: the stock levels, then the archived products. */
const TABS = [...STOCK_TABS, { id: "archived", label: "Archived" }];

export function ProductsView({
  openNew,
  initialFilter,
}: {
  openNew?: boolean;
  initialFilter?: string;
}) {
  return (
    <RequireAuth>
      <Workspace pathname="/">
        {(data) => <Products data={data} openNew={openNew} initialFilter={initialFilter} />}
      </Workspace>
    </RequireAuth>
  );
}

function Products({
  data,
  openNew,
  initialFilter,
}: {
  data: WorkspaceData;
  openNew?: boolean;
  initialFilter?: string;
}) {
  const router = useRouter();
  // `undefined` is closed, `null` is a new product, a product is an edit.
  const [editing, setEditing] = useState<Product | null | undefined>(
    openNew ? null : undefined,
  );
  const [tab, setTab] = useState(initialFilter === "reorder" ? "reorder" : "all");

  // ⌘K "New product" and "Needs reorder" navigate here while the list may
  // already be mounted.
  useEffect(() => {
    if (initialFilter === "reorder") setTab("reorder");
  }, [initialFilter]);
  useEffect(() => {
    if (openNew) setEditing(null);
  }, [openNew]);

  // "c" creates a product. Ignored while typing or with a dialog open.
  useEffect(() => {
    function onKey(event: KeyboardEvent) {
      const target = event.target as HTMLElement | null;
      const typing =
        !!target &&
        (target.tagName === "INPUT" || target.tagName === "TEXTAREA" || target.isContentEditable);
      if (typing || event.metaKey || event.ctrlKey || event.altKey) return;
      if (document.querySelector("[role=dialog], [role=alertdialog], [role=menu]")) return;
      if (event.key === "c") {
        event.preventDefault();
        setEditing(null);
      }
    }
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const level = (id: string) => data.levels.get(id) ?? 0;
  const counts: Record<string, number> = {
    ...stockTabCounts(data.summary),
    archived: data.products.filter((product) => product.archived).length,
  };
  const rows = data.products
    .filter((product) =>
      tab === "archived"
        ? product.archived
        : !product.archived && inStockTab(tab, stockState(level(product.id), product.reorderPoint)),
    )
    .sort((a, b) => a.sku.localeCompare(b.sku));

  async function save(draft: ProductDraft) {
    if (editing) {
      await db.update("Product", editing.id, { ...draft });
      toast("Product saved", { description: draft.name });
    } else {
      await db.insert("Product", { ...draft, archived: false });
      toast("Product created", { description: `${draft.sku} · ${draft.name}` });
    }
  }

  /** Rejects when the write fails, so the archive dialog stays open. */
  function setArchived(product: Product, archived: boolean) {
    return reportFailure(
      archived ? "The product was not archived" : "The product was not restored",
      async () => {
        await callFn("setProductArchived", { productId: product.id, archived });
        toast(archived ? "Product archived" : "Product restored", { description: product.name });
      },
    );
  }

  return (
    <>
      <PageHeader title="Products" count={data.navCounts["/"]}>
        <Button size="sm" variant="outline" onClick={() => data.recordMovement()}>
          <ArrowLeftRight />
          <span className="max-sm:sr-only">Record movement</span>
          <Kbd className="max-md:hidden">M</Kbd>
        </Button>
        <Button size="sm" onClick={() => setEditing(null)}>
          <Plus />
          <span className="max-sm:sr-only">New product</span>
        </Button>
      </PageHeader>

      <SummaryBar summary={data.summary} />

      <FilterTabs
        label="Stock level"
        value={tab}
        onChange={setTab}
        tabs={TABS.map((t) => ({ id: t.id, label: t.label, count: counts[t.id] }))}
      />

      <ProductsTable
        products={rows}
        levels={data.levels}
        loading={data.loading}
        onOpen={(product) => router.push(`/products/${product.id}`)}
        actions={(product) => (
          <ProductActions
            name={product.name}
            archived={Boolean(product.archived)}
            onRecordMovement={() => data.recordMovement(product.id)}
            onEdit={() => setEditing(product)}
            onArchive={() => setArchived(product, true)}
            onRestore={() => void setArchived(product, false).catch(() => {})}
          />
        )}
        empty={
          tab === "all" ? (
            <EmptyState
              icon={<Boxes />}
              title="No products"
              description="Add a product, then record what you receive. On hand is the sum of the movements."
              action={
                <Button size="sm" onClick={() => setEditing(null)}>
                  <Plus />
                  New product
                </Button>
              }
            />
          ) : tab === "archived" ? (
            <EmptyState
              icon={<Boxes />}
              title="No archived products"
              description="An archived product leaves the stock list. Its movements stay in the ledger."
            />
          ) : (
            <EmptyState
              icon={<Boxes />}
              title={tab === "out" ? "No product is out of stock" : "No product needs a reorder"}
              description="Every active product is above its reorder point."
            />
          )
        }
      />

      <ProductDialog
        open={editing !== undefined}
        product={editing ?? undefined}
        onOpenChange={(open) => {
          if (!open) setEditing(undefined);
        }}
        onSave={save}
      />
    </>
  );
}
