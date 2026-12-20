"use client";

import { useEffect, useMemo, useRef, useState } from "react";
import { db, callFn } from "@pylonsync/react";
import { useAuth } from "@pylonsync/client";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Skeleton } from "@/components/ui/skeleton";
import { Toaster, toast } from "@/components/ui/toast";
import { reportFailure } from "@/lib/report-failure";
import { LiveDot } from "@/components/marketing";
import { DashboardHeader } from "@/components/dashboard/dashboard-header";
import { StatCards } from "@/components/dashboard/stat-cards";
import { BookingTabs } from "@/components/dashboard/booking-tabs";
import { BookingSheet } from "@/components/dashboard/booking-sheet";
import { CancelBookingDialog } from "@/components/dashboard/cancel-booking-dialog";
import { OwnerOnly } from "@/components/dashboard/owner-only";
import { MapHint } from "@/components/dashboard/map-hint";
import { siteConfig } from "@/lib/site.config";
import { BOOKING_PAGE } from "@/lib/bookings-query";
import { isChangeable, type BookingTab } from "@/lib/bookings-view";
import { usePagedList } from "@/lib/use-paged-list";
import type { PageCursor } from "@/lib/key-page";
import type { BookingPageResult, BookingResult, BookingRow, BookingSummaryResult } from "@/lib/booking";

type Summary = Extract<BookingSummaryResult, { authorized: true }>;

/** How often the open dashboard loads again, so bookings that start or end move between tabs. */
const CLOCK_MS = 60_000;

// The owner's bookings. The list updates live through the SAME public
// BookedSlot projection the picker reads: `db.useQuery("BookedSlot")`
// re-renders when a slot is taken or freed in any tab, and that change loads
// the counts and the open tab again. Customer details travel only through
// the owner-only `bookingsForOwner` call, one page at a time.
export function DashboardView({ email }: { email: string }) {
  const { signOut } = useAuth();
  const { data: slotRows } = db.useQuery<{ id: string }>("BookedSlot");
  // Changes when any slot is taken or freed, even when one of each happens
  // between two renders.
  const liveKey = useMemo(() => slotRows.map((s) => s.id).join(","), [slotRows]);
  // Counts once a minute. A booking moves from Upcoming to Past when it ends,
  // with no change to the booked slots.
  const [clock, setClock] = useState(0);
  useEffect(() => {
    const timer = setInterval(() => setClock((n) => n + 1), CLOCK_MS);
    return () => clearInterval(timer);
  }, []);

  const [tab, setTab] = useState<BookingTab>("upcoming");
  const [summary, setSummary] = useState<Summary | null>(null);
  const [summaryDenied, setSummaryDenied] = useState(false);
  const [summaryError, setSummaryError] = useState<string | null>(null);
  // The bookings with a confirm or cancel request in flight, until the list
  // reloads after it. The ref blocks a second request for the same booking.
  const busyRef = useRef(new Set<string>());
  const [busyIds, setBusyIds] = useState<ReadonlySet<string>>(() => new Set());
  // The booking in the sheet and the one in the cancel dialog. A booking can
  // leave the open tab (a confirmed booking leaves To confirm), so each keeps
  // its own copy, which the loaded rows replace while they contain it.
  const [opened, setOpened] = useState<BookingRow | null>(null);
  const [cancelling, setCancelling] = useState<BookingRow | null>(null);

  const list = usePagedList<BookingRow>(
    tab,
    async (after: PageCursor | null) => {
      const answer = await callFn<BookingPageResult>("bookingsForOwner", after ? { tab, after } : { tab });
      return answer;
    },
    BOOKING_PAGE,
  );

  // Each summary load takes a number, and only the newest one is shown, so
  // a slow answer cannot replace newer counts.
  const summaryGeneration = useRef(0);
  async function loadSummary() {
    const mine = ++summaryGeneration.current;
    try {
      const result = await callFn<BookingSummaryResult>("bookingSummaryForOwner", {});
      if (mine !== summaryGeneration.current) return;
      if (!result.authorized) {
        setSummaryDenied(true);
        return;
      }
      setSummary(result);
      setSummaryDenied(false);
      setSummaryError(null);
    } catch (err) {
      if (mine === summaryGeneration.current) setSummaryError(err instanceof Error ? err.message : String(err));
    }
  }

  async function reload() {
    await Promise.all([loadSummary(), list.refresh()]);
  }

  // In `pylon dev` an empty booking book gets demo appointments
  // (functions/seedDemo.ts). On a deploy the call returns without writing.
  useEffect(() => {
    void reportFailure("The demo bookings were not added", () => callFn("seedDemo", {})).catch(() => {});
  }, []);

  useEffect(() => {
    void loadSummary();
    // Load the counts again when the live booked-slot set changes, when the
    // owner opens a tab (its rows are read now, so its count must be too),
    // and on the clock.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [liveKey, tab, clock]);

  const firstLive = useRef(true);
  useEffect(() => {
    // The list loads its first page itself. Later slot changes load it again.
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

  const live = (row: BookingRow | null) => (row ? (list.rows?.find((b) => b.id === row.id) ?? row) : null);
  // When the booking in the sheet or the cancel dialog is not in the loaded
  // rows, read it by id, so a change from another tab shows there too. A
  // booking that no longer exists closes them. Only the newest read counts.
  // A refused read closes them and loads the dashboard again, which shows
  // the refusal. A failed read closes them and shows the error, so no action
  // runs on a booking that was not read.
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
      if (!id || list.rows.some((b) => b.id === id)) continue;
      const close = () => set((cur) => (cur?.id === id ? null : cur));
      void callFn<BookingResult>("bookingForOwner", { bookingId: id })
        .then((answer) => {
          if (mine !== detailGeneration.current) return;
          if (!answer.authorized) {
            close();
            void reload();
            return;
          }
          set((cur) => (cur?.id === id ? answer.booking : cur));
        })
        .catch((err) => {
          if (mine !== detailGeneration.current) return;
          close();
          toast("The booking did not load", { description: err instanceof Error ? err.message : undefined });
        });
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [list.rows, openedId, cancellingId]);
  const open = live(opened);
  const cancelTarget = live(cancelling);
  // A booking that can no longer change leaves the cancel dialog, so it is
  // not read again on each reload.
  useEffect(() => {
    if (cancelTarget && !isChangeable(cancelTarget)) setCancelling(null);
  }, [cancelTarget]);
  const setStatus = (id: string, status: string) => {
    const patch = (row: BookingRow | null) => (row?.id === id ? { ...row, status } : row);
    setOpened(patch);
    setCancelling(patch);
  };

  // Runs one request for a booking, then loads the list again. The reload
  // also runs after a failure: another tab may have changed the booking.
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

  const confirmOne = (booking: BookingRow) =>
    whileBusy(booking.id, async () => {
      await reportFailure("The booking was not confirmed", () => callFn("confirmBooking", { bookingId: booking.id }));
      setStatus(booking.id, "confirmed");
      toast.success("Booking confirmed", { description: booking.customerName });
    });
  const confirm = (booking: BookingRow) => void confirmOne(booking).catch(() => {});

  const cancelOne = (booking: BookingRow) =>
    whileBusy(booking.id, async () => {
      await reportFailure("The booking was not cancelled", () => callFn("cancelBooking", { bookingId: booking.id }));
      setStatus(booking.id, "cancelled");
      toast.success("Booking cancelled", { description: "The time is open on the booking page again." });
    });

  // The sheet and the dialogs show only over a loaded, authorized dashboard.
  // A reload that fails or is refused replaces the list with a message and
  // closes them.
  const ready = summary !== null && !summaryDenied && !list.denied && !summaryError && !list.error;
  useEffect(() => {
    if (ready) return;
    setOpened(null);
    setCancelling(null);
  }, [ready]);

  async function signOutAndLeave() {
    await signOut();
    window.location.assign("/");
  }

  return (
    <div className="flex min-h-screen flex-col bg-cream text-ink">
      <DashboardHeader brandName={siteConfig.brand.name} email={email} onSignOut={signOutAndLeave} />
      <main className="mx-auto flex w-full max-w-5xl flex-1 flex-col gap-10 px-6 py-10 sm:py-12">
        <div className="flex flex-col gap-3 sm:flex-row sm:items-end sm:justify-between">
          <div className="flex flex-col gap-3">
            <h1 className="font-display text-[3.5rem] leading-none sm:text-[4.5rem]">Bookings</h1>
            <p className="max-w-lg text-[15px] leading-relaxed text-muted-foreground">
              A new booking shows here when a customer books. When you cancel a booking, the time opens on
              the site again.
            </p>
          </div>
          <p className="flex items-center gap-2 text-[13px] font-medium">
            <LiveDot />
            Live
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
            <StatCards
              stats={{
                upcoming: summary.counts.upcoming,
                today: summary.today,
                pending: summary.counts.pending,
                nextWeekUsd: summary.nextWeekUsd,
              }}
            />
            <BookingTabs
              tab={tab}
              onTabChange={setTab}
              counts={summary.counts}
              rows={list.rows}
              hasMore={list.hasMore}
              loadingMore={list.loadingMore}
              onShowMore={list.showMore}
              services={siteConfig.services.items}
              busyIds={busyIds}
              onOpen={setOpened}
              onConfirm={confirm}
              onCancel={setCancelling}
            />
            {!siteConfig.location.mapEmbedUrl ? <MapHint /> : null}
          </>
        )}
      </main>

      <BookingSheet
        booking={ready ? open : null}
        service={siteConfig.services.items.find((s) => s.slug === open?.serviceSlug)}
        busy={open ? busyIds.has(open.id) : false}
        onOpenChange={(next) => {
          if (!next) setOpened(null);
        }}
        onConfirm={confirm}
        onCancel={setCancelling}
      />
      <CancelBookingDialog
        booking={ready && cancelTarget && isChangeable(cancelTarget) ? cancelTarget : null}
        onOpenChange={(next) => {
          if (!next) setCancelling(null);
        }}
        onCancel={cancelOne}
      />
      <Toaster />
    </div>
  );
}

function DashboardSkeleton() {
  return (
    <div className="flex flex-col gap-10">
      <div className="grid grid-cols-2 gap-3 lg:grid-cols-4">
        {[0, 1, 2, 3].map((i) => (
          <Skeleton key={i} className="h-24 bg-ink/10" />
        ))}
      </div>
      <Skeleton className="h-8 w-80 max-w-full bg-ink/10" />
      <Skeleton className="h-72 bg-ink/10" />
    </div>
  );
}
