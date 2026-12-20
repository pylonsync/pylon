"use client";

import { useEffect, useRef, useState } from "react";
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
import { usePagedList } from "@/lib/use-paged-list";
import type { PageCursor } from "@/lib/key-page";
import {
  ORDER_PAGE,
  canCancel,
  type OrderPageResult,
  type OrderResult,
  type OrderRow,
  type OrderSummaryResult,
  type OrderTab,
  type ProductRow,
} from "@/lib/shop";

type Summary = Extract<OrderSummaryResult, { authorized: true }>;

/** How often the open dashboard loads again. A paid cart changes no stock, so no live change shows it. */
const CLOCK_MS = 60_000;

// The owner's live dashboard. Stock rides the public Product entity
// (`db.useQuery`), so the stock list updates live as orders land; that same
// change also loads the counts and the open tab again, so new orders appear
// without a refresh. Customer PII only travels through the owner-gated
// `ordersForOwner` call, one page at a time.
export function DashboardView({ email }: { email: string }) {
  const { signOut } = useAuth();
  const { data: products } = db.useQuery<ProductRow>("Product");
  // Changes whenever any product's stock moves: a new order landed, or one
  // was cancelled or restocked.
  const liveKey = products.map((p) => `${p.id}:${p.stock}`).join(",");
  const [clock, setClock] = useState(0);
  useEffect(() => {
    const timer = setInterval(() => setClock((n) => n + 1), CLOCK_MS);
    return () => clearInterval(timer);
  }, []);

  const [tab, setTab] = useState<OrderTab>("open");
  const [summary, setSummary] = useState<Summary | null>(null);
  const [summaryDenied, setSummaryDenied] = useState(false);
  const [summaryError, setSummaryError] = useState<string | null>(null);
  // The rows with a request in flight, until the list reloads after it. The
  // ref blocks a second request for the same row.
  const busyRef = useRef(new Set<string>());
  const [busyIds, setBusyIds] = useState<ReadonlySet<string>>(() => new Set());
  // The order in the sheet and the one in the cancel dialog. An order can
  // leave the open tab (a fulfilled order leaves To fulfill), so each keeps
  // its own copy, which the loaded rows replace while they contain it.
  const [opened, setOpened] = useState<OrderRow | null>(null);
  const [cancelling, setCancelling] = useState<OrderRow | null>(null);
  // The product id only. The dialog reads the live row, so its stock follows
  // orders placed while it is open.
  const [restockingId, setRestockingId] = useState<string | null>(null);
  const restocking = products.find((p) => p.id === restockingId) ?? null;

  const list = usePagedList<OrderRow>(
    tab,
    (after: PageCursor | null) => callFn<OrderPageResult>("ordersForOwner", after ? { tab, after } : { tab }),
    ORDER_PAGE,
  );

  // Each summary load takes a number, and only the newest one is shown, so
  // a slow answer cannot replace newer counts.
  const summaryGeneration = useRef(0);
  async function loadSummary() {
    const mine = ++summaryGeneration.current;
    try {
      const r = await callFn<OrderSummaryResult>("orderSummaryForOwner", {});
      if (mine !== summaryGeneration.current) return;
      if (!r.authorized) {
        setSummaryDenied(true);
        return;
      }
      setSummary(r);
      setSummaryDenied(false);
      setSummaryError(null);
    } catch (e) {
      if (mine === summaryGeneration.current) setSummaryError(e instanceof Error ? e.message : String(e));
    }
  }

  async function reload() {
    await Promise.all([loadSummary(), list.refresh()]);
  }

  useEffect(() => {
    void loadSummary();
    // Load the counts again when stock moves, when the owner opens a tab (its
    // rows are read now, so its count must be too), and on the clock.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [liveKey, tab, clock]);

  const firstLive = useRef(true);
  useEffect(() => {
    // The list loads its first page itself. Later stock changes load it again.
    if (firstLive.current) {
      firstLive.current = false;
      return;
    }
    void list.refresh();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [liveKey]);
  useEffect(() => {
    // The clock loads the list again, unless a load runs now: a slow load
    // finishes instead of starting again on each tick.
    if (clock > 0) void list.refreshIfIdle();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [clock]);

  const live = (row: OrderRow | null) => (row ? (list.rows?.find((o) => o.id === row.id) ?? row) : null);
  // When the order in the sheet or the cancel dialog is not in the loaded
  // rows, read it by id, so a change from the webhook or another tab shows
  // there too. An order that no longer exists closes them. Only the newest
  // read counts. A refused read closes them and loads the dashboard again,
  // which shows the refusal. A failed read closes them and shows the error,
  // so no action runs on an order that was not read.
  const openedId = opened?.id;
  const cancellingId = cancelling?.id;
  const detailGeneration = useRef(0);
  useEffect(() => {
    if (!list.rows) return;
    const mine = ++detailGeneration.current;
    for (const [id, set] of [
      [openedId, setOpened],
      [cancellingId, setCancelling],
    ] as const) {
      if (!id || list.rows.some((o) => o.id === id)) continue;
      const close = () => set((cur) => (cur?.id === id ? null : cur));
      void callFn<OrderResult>("orderForOwner", { orderId: id })
        .then((answer) => {
          if (mine !== detailGeneration.current) return;
          if (!answer.authorized) {
            close();
            void reload();
            return;
          }
          set((cur) => (cur?.id === id ? answer.order : cur));
        })
        .catch((err) => {
          if (mine !== detailGeneration.current) return;
          close();
          toast("The order did not load", { description: err instanceof Error ? err.message : undefined });
        });
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [list.rows, openedId, cancellingId]);
  const open = live(opened);
  // The live row, so the dialog closes when the order can no longer be
  // cancelled, for example when the webhook releases an unpaid cart.
  const cancelTarget = live(cancelling);
  // An order that can no longer be cancelled leaves the cancel dialog, so it
  // is not read again on each reload.
  useEffect(() => {
    if (cancelTarget && !canCancel(cancelTarget.status)) setCancelling(null);
  }, [cancelTarget]);
  const setStatus = (id: string, status: string) => {
    const patch = (row: OrderRow | null) => (row?.id === id ? { ...row, status } : row);
    setOpened(patch);
    setCancelling(patch);
  };

  // Runs one request for a row, then loads the list again. The reload also
  // runs after a failure: another tab may have changed the row.
  async function whileBusy(id: string, request: () => Promise<void>) {
    if (busyRef.current.has(id)) return;
    busyRef.current.add(id);
    setBusyIds(new Set(busyRef.current));
    try {
      await request();
    } finally {
      try {
        await reload();
      } finally {
        busyRef.current.delete(id);
        setBusyIds(new Set(busyRef.current));
      }
    }
  }

  const fulfillOne = (order: OrderRow) =>
    whileBusy(order.id, async () => {
      await reportFailure("The order was not fulfilled", () => callFn("fulfillOrder", { orderId: order.id }));
      setStatus(order.id, "fulfilled");
      toast.success("Order fulfilled", { description: `${order.qty}× ${order.productName}` });
    });
  const fulfill = (order: OrderRow) => void fulfillOne(order).catch(() => {});

  const cancelOne = (order: OrderRow) =>
    whileBusy(order.id, async () => {
      await reportFailure("The order was not cancelled", () => callFn("cancelOrder", { orderId: order.id }));
      setStatus(order.id, "cancelled");
      toast.success("Order cancelled", { description: `${order.qty} back on the shelf.` });
    });

  async function restock(product: ProductRow, add: number) {
    const r = await reportFailure("The stock was not added", () =>
      callFn<{ ok: boolean; stock: number }>("restockProduct", { slug: product.slug, add }),
    );
    toast.success("Stock added", { description: `${product.name}: ${r.stock} in stock.` });
  }

  // The sheet and the dialogs show only over a loaded, authorized dashboard.
  // A reload that fails or is refused replaces the list with a message and
  // closes them.
  const ready = summary !== null && !summaryDenied && !list.denied && !summaryError && !list.error;
  useEffect(() => {
    if (ready) return;
    setOpened(null);
    setCancelling(null);
    setRestockingId(null);
  }, [ready]);

  async function signOutAndLeave() {
    await signOut();
    window.location.assign("/");
  }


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

        {summaryDenied || list.denied ? (
          <OwnerOnly email={email} />
        ) : summaryError || list.error ? (
          <Alert variant="destructive">
            <AlertDescription>{summaryError ?? list.error}</AlertDescription>
          </Alert>
        ) : !summary ? (
          <DashboardSkeleton />
        ) : (
          <>
            <StatCards stats={summary.stats} />
            <OrderTabs
              counts={summary.counts}
              rows={list.rows}
              hasMore={list.hasMore}
              loadingMore={list.loadingMore}
              onShowMore={list.showMore}
              value={tab}
              onValueChange={setTab}
              busyIds={busyIds}
              onOpen={setOpened}
              onFulfill={fulfill}
              onCancel={setCancelling}
            />
            <StockList products={products} onRestock={(product) => setRestockingId(product.id)} />
          </>
        )}
      </main>

      <OrderSheet
        order={ready ? open : null}
        busy={open ? busyIds.has(open.id) : false}
        onOpenChange={(next) => {
          if (!next) setOpened(null);
        }}
        onFulfill={fulfill}
        onCancel={setCancelling}
      />
      <CancelOrderDialog
        order={ready && cancelTarget && canCancel(cancelTarget.status) ? cancelTarget : null}
        onOpenChange={(next) => {
          if (!next) setCancelling(null);
        }}
        onCancel={cancelOne}
      />
      <RestockDialog
        product={ready ? restocking : null}
        onOpenChange={(next) => {
          if (!next) setRestockingId(null);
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
