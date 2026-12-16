"use client";

import { useEffect, useState } from "react";
import { db, callFn } from "@pylonsync/react";
import { useAuth } from "@pylonsync/client";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Skeleton } from "@/components/ui/skeleton";
import { Toaster, toast } from "@/components/ui/toast";
import { reportFailure } from "@/lib/report-failure";
import { DashboardHeader } from "@/components/dashboard/dashboard-header";
import { StatCards } from "@/components/dashboard/stat-cards";
import { OrderTabs } from "@/components/dashboard/order-tabs";
import { OrderSheet } from "@/components/dashboard/order-sheet";
import { CancelOrderDialog } from "@/components/dashboard/cancel-order-dialog";
import { StockList } from "@/components/dashboard/stock-list";
import { RestockDialog } from "@/components/dashboard/restock-dialog";
import { OwnerOnly } from "@/components/dashboard/owner-only";
import { siteConfig } from "@/lib/site.config";
import { canCancel, orderStats, type OrderRow, type OrderTab, type OwnerOrdersResult, type ProductRow } from "@/lib/shop";

// The owner's live dashboard. Stock rides the public Product entity
// (`db.useQuery`), so the stock list updates live as orders land; that same
// change also loads the owner-gated `ordersForOwner` again, so new orders
// appear without a refresh. Customer PII only travels through that gated call.
export function DashboardView({ email }: { email: string }) {
  const { signOut } = useAuth();
  const { data: products } = db.useQuery<ProductRow>("Product");
  // Changes whenever any product's stock moves: a new order landed, or one
  // was cancelled or restocked.
  const liveKey = products.reduce((s, p) => s + p.stock, 0) + ":" + products.length;

  const [orders, setOrders] = useState<OrderRow[] | null>(null);
  const [denied, setDenied] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [tab, setTab] = useState<OrderTab>("open");
  const [openId, setOpenId] = useState<string | null>(null);
  const [cancelling, setCancelling] = useState<OrderRow | null>(null);
  const [restocking, setRestocking] = useState<ProductRow | null>(null);

  async function load() {
    try {
      const r = await callFn<OwnerOrdersResult>("ordersForOwner", {});
      if (!r.authorized) {
        setDenied(true);
        return;
      }
      setOrders(r.orders);
      setDenied(false);
      setError(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }

  useEffect(() => {
    void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [liveKey]);

  async function fulfillOne(order: OrderRow) {
    setBusyId(order.id);
    try {
      await reportFailure("The order was not fulfilled", () => callFn("fulfillOrder", { orderId: order.id }));
      toast.success("Order fulfilled", { description: `${order.qty}× ${order.productName}` });
    } finally {
      setBusyId(null);
      // Load again after a failure too: the order may have changed meanwhile.
      await load();
    }
  }
  const fulfill = (order: OrderRow) => void fulfillOne(order).catch(() => {});

  async function cancelOne(order: OrderRow) {
    setBusyId(order.id);
    try {
      await reportFailure("The order was not cancelled", () => callFn("cancelOrder", { orderId: order.id }));
      toast.success("Order cancelled", { description: `${order.qty} back on the shelf.` });
    } finally {
      setBusyId(null);
      await load();
    }
  }

  async function restock(product: ProductRow, add: number) {
    const r = await reportFailure("The stock was not added", () =>
      callFn<{ ok: boolean; stock: number }>("restockProduct", { slug: product.slug, add }),
    );
    toast.success("Stock added", { description: `${product.name}: ${r.stock} in stock.` });
  }

  async function signOutAndLeave() {
    await signOut();
    window.location.assign("/");
  }

  const open = orders?.find((o) => o.id === openId) ?? null;
  // The live row, so the dialog closes when the order can no longer be
  // cancelled, for example when the webhook releases an unpaid cart.
  const cancelTarget = orders?.find((o) => o.id === cancelling?.id) ?? null;

  return (
    <div className="flex min-h-screen flex-col bg-background text-foreground">
      <DashboardHeader brandName={siteConfig.brand.name} email={email} onSignOut={signOutAndLeave} />
      <main className="mx-auto flex w-full max-w-4xl flex-1 flex-col gap-8 px-6 py-10">
        <div className="flex flex-col gap-2">
          <h1 className="font-display text-[2.5rem] font-light leading-none tracking-[-0.02em]">Orders</h1>
          <p className="max-w-lg text-[14px] text-muted-foreground">
            A new order shows here when a customer checks out. When you cancel an order, its units go back on
            the shelf.
          </p>
        </div>

        {denied ? (
          <OwnerOnly email={email} />
        ) : error ? (
          <Alert variant="destructive">
            <AlertDescription>{error}</AlertDescription>
          </Alert>
        ) : !orders ? (
          <DashboardSkeleton />
        ) : (
          <>
            <StatCards stats={orderStats(orders)} />
            <OrderTabs
              orders={orders}
              value={tab}
              onValueChange={setTab}
              busyId={busyId}
              onOpen={(o) => setOpenId(o.id)}
              onFulfill={fulfill}
              onCancel={setCancelling}
            />
            <StockList products={products} onRestock={setRestocking} />
          </>
        )}
      </main>

      <OrderSheet
        order={open}
        busy={busyId === open?.id}
        onOpenChange={(next) => {
          if (!next) setOpenId(null);
        }}
        onFulfill={fulfill}
        onCancel={setCancelling}
      />
      <CancelOrderDialog
        order={cancelTarget && canCancel(cancelTarget.status) ? cancelTarget : null}
        onOpenChange={(next) => {
          if (!next) setCancelling(null);
        }}
        onCancel={cancelOne}
      />
      <RestockDialog
        product={restocking}
        onOpenChange={(next) => {
          if (!next) setRestocking(null);
        }}
        onRestock={restock}
      />
      <Toaster />
    </div>
  );
}

function DashboardSkeleton() {
  return (
    <div className="flex flex-col gap-8">
      <div className="grid gap-3 sm:grid-cols-3">
        {[0, 1, 2].map((i) => (
          <Skeleton key={i} className="h-20" />
        ))}
      </div>
      <Skeleton className="h-48" />
      <Skeleton className="h-40" />
    </div>
  );
}
