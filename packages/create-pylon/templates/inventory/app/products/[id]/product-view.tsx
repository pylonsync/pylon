"use client";

import { useState } from "react";
import { Link, callFn, db } from "@pylonsync/react";
import { ArrowLeftRight, ChevronRight } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { toast } from "@/components/ui/toast";
import { reportFailure } from "@/lib/report-failure";
import { PageHeader } from "@/components/page-header";
import { EmptyState } from "@/components/empty-state";
import { CategoryTile } from "@/components/category-tile";
import { MovementHistory } from "@/components/movement-history";
import { ProductActions } from "@/components/product-actions";
import { ArchiveProductDialog, type ArchiveTarget } from "@/components/archive-product-dialog";
import { ProductDialog, type ProductDraft } from "@/components/product-dialog";
import { ProductFacts } from "@/components/product-facts";
import { RequireAuth } from "@/components/require-auth";
import { Workspace, type WorkspaceData } from "../../workspace";

export function ProductView({ productId }: { productId: string }) {
  return (
    <RequireAuth>
      <Workspace pathname="/">
        {(data) => (
          // Keyed by id: moving to another product starts with closed dialogs.
          <ProductDetail key={productId} data={data} productId={productId} />
        )}
      </Workspace>
    </RequireAuth>
  );
}

function ProductDetail({ data, productId }: { data: WorkspaceData; productId: string }) {
  const [editing, setEditing] = useState(false);
  const [archiving, setArchiving] = useState<ArchiveTarget | null>(null);
  const product = data.products.find((p) => p.id === productId);

  if (!product) {
    return (
      <>
        <PageHeader title="Product" />
        <EmptyState
          title={data.loading ? "Loading the product…" : "Product not found"}
          description={data.loading ? undefined : "Somebody deleted it, or the link is wrong."}
          action={
            data.loading ? undefined : (
              <Button size="sm" variant="secondary" render={<Link href="/" />}>
                Back to products
              </Button>
            )
          }
        />
      </>
    );
  }

  const current = product;
  const quantity = data.levels.get(current.id) ?? 0;
  const archived = Boolean(current.archived);

  async function save(draft: Partial<ProductDraft>) {
    // Only the changed fields. Nothing changed means nothing to write.
    if (Object.keys(draft).length === 0) return;
    await db.update("Product", current.id, draft);
    toast("Product saved", { description: draft.name ?? current.name });
  }

  /** Rejects when the write fails, so the archive dialog stays open. */
  function setArchived(next: boolean) {
    return reportFailure(next ? "The product was not archived" : "The product was not restored", async () => {
      await callFn("setProductArchived", { productId: current.id, archived: next });
      toast(next ? "Product archived" : "Product restored", { description: current.name });
    });
  }

  return (
    <>
      <PageHeader
        title={current.name}
        leading={
          <Link
            href="/"
            className="hidden items-center gap-1 text-sm text-muted-foreground transition-colors hover:text-foreground md:inline-flex"
          >
            Products
            <ChevronRight className="size-3.5" />
          </Link>
        }
      >
        {archived ? null : (
          <Button size="sm" onClick={() => data.recordMovement(current.id)}>
            <ArrowLeftRight />
            <span className="max-sm:sr-only">Record movement</span>
          </Button>
        )}
        <ProductActions
          name={current.name}
          archived={archived}
          onRecordMovement={() => data.recordMovement(current.id)}
          onEdit={() => setEditing(true)}
          onArchive={() => setArchiving({ id: current.id, name: current.name })}
          onRestore={() => void setArchived(false).catch(() => {})}
        />
      </PageHeader>

      <div className="min-h-0 flex-1 overflow-y-auto">
        <div className="mx-auto flex max-w-4xl flex-col gap-6 px-4 py-5 md:px-8 md:py-8">
          <div className="flex items-center gap-3.5">
            <CategoryTile category={current.category} className="size-11 rounded-lg [&_svg]:size-5" />
            <div className="min-w-0">
              <div className="flex min-w-0 items-center gap-2">
                <h2 className="truncate text-xl font-semibold tracking-tight md:text-2xl">
                  {current.name}
                </h2>
                {archived ? <Badge variant="outline">Archived</Badge> : null}
              </div>
              <p className="mt-0.5 truncate text-sm text-muted-foreground">
                <span className="font-mono">{current.sku}</span>
                {current.category ? ` · ${current.category}` : ""}
              </p>
            </div>
          </div>

          <ProductFacts product={current} quantity={quantity} />

          <section aria-labelledby="history-heading" className="flex flex-col gap-3">
            <div>
              <h3 id="history-heading" className="text-sm font-semibold">
                History
              </h3>
              <p className="mt-1 text-sm text-muted-foreground">
                On hand is the sum of these movements. Nobody can edit a movement. To correct
                one, record a new movement.
              </p>
            </div>
            <MovementHistory
              movements={data.movements.filter((movement) => movement.productId === current.id)}
              quantity={quantity}
              actorName={data.actorName}
            />
          </section>
        </div>
      </div>

      <ArchiveProductDialog
        target={archiving}
        nameOf={(id) => (current?.id === id ? current.name : undefined)}
        onTargetChange={setArchiving}
        onArchive={() => setArchived(true)}
      />

      <ProductDialog
        open={editing}
        product={current}
        onOpenChange={setEditing}
        onSave={save}
      />
    </>
  );
}
