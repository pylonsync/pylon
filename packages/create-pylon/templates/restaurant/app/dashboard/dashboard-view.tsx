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
import { DayStrip } from "@/components/dashboard/day-strip";
import { SeatingList } from "@/components/dashboard/seating-list";
import { ReservationSheet } from "@/components/dashboard/reservation-sheet";
import { CancelReservationDialog } from "@/components/dashboard/cancel-reservation-dialog";
import { OwnerOnly } from "@/components/dashboard/owner-only";
import { MapHint } from "@/components/dashboard/map-hint";
import { siteConfig } from "@/lib/site.config";
import { businessDayKey } from "@/lib/slots";
import { BOOK_PAGE } from "@/lib/book-query";
import { dayRange, isPast, openDayKeys } from "@/lib/reservations-view";
import { usePagedList } from "@/lib/use-paged-list";
import type { PageCursor } from "@/lib/key-page";
import type {
  BookPageResult,
  BookRow,
  BookSummaryResult,
  ReservationResult,
  ReservationRow,
} from "@/lib/reservation";

type Summary = Extract<BookSummaryResult, { authorized: true }>;

/** How often the open dashboard loads again, so the day and the time-based counts stay current. */
const CLOCK_MS = 60_000;

// The owner's reservations. The book updates live through the SAME public
// ReservationSlot markers the picker reads: `db.useQuery` re-renders when a
// table is taken or freed in any tab, and that change loads the counts and
// the open day again. Guest details travel only through the owner-only
// `reservationsForOwner` call, one day and one page at a time.
export function DashboardView({ email }: { email: string }) {
  const { signOut } = useAuth();
  const { data: markers } = db.useQuery<{ id: string }>("ReservationSlot");
  // Changes when any table is taken or freed, even when one of each happens
  // between two renders.
  const liveKey = useMemo(() => markers.map((m) => m.id).join(","), [markers]);
  // Counts once a minute. A reservation leaves Upcoming after its grace
  // period, and the restaurant's day changes at midnight, with no change to
  // the markers.
  const [clock, setClock] = useState(0);
  useEffect(() => {
    const timer = setInterval(() => setClock((n) => n + 1), CLOCK_MS);
    return () => clearInterval(timer);
  }, []);

  const nowMs = Date.now();
  const { hours, timeZone } = siteConfig.reservations;
  const todayKey = businessDayKey(0, nowMs, timeZone);
  const dayKeys = openDayKeys(hours, timeZone, nowMs);
  const [day, setDay] = useState<string | null>(null);
  const selectedKey = day && dayKeys.includes(day) ? day : (dayKeys[0] ?? todayKey);

  const [summary, setSummary] = useState<Summary | null>(null);
  const [summaryDenied, setSummaryDenied] = useState(false);
  const [summaryError, setSummaryError] = useState<string | null>(null);
  // The rows with a request in flight, until the list reloads after it. The
  // ref blocks a second request for the same row.
  const busyRef = useRef(new Set<string>());
  const [busyIds, setBusyIds] = useState<ReadonlySet<string>>(() => new Set());
  // The reservation in the sheet and the one in the cancel dialog. Each keeps
  // its own copy, which the loaded rows replace while they contain it.
  const [opened, setOpened] = useState<ReservationRow | null>(null);
  const [cancelling, setCancelling] = useState<ReservationRow | null>(null);

  const list = usePagedList<BookRow>(
    selectedKey,
    (after: PageCursor | null) => {
      const range = dayRange(selectedKey, timeZone);
      return callFn<BookPageResult>("reservationsForOwner", after ? { day: range, after } : { day: range });
    },
    BOOK_PAGE,
  );

  // Each summary load takes a number, and only the newest one is shown, so
  // a slow answer cannot replace newer counts.
  const summaryGeneration = useRef(0);
  async function loadSummary() {
    const mine = ++summaryGeneration.current;
    try {
      const now = Date.now();
      const result = await callFn<BookSummaryResult>("reservationSummaryForOwner", {
        days: openDayKeys(hours, timeZone, now).map((key) => dayRange(key, timeZone)),
        today: dayRange(businessDayKey(0, now, timeZone), timeZone),
      });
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

  // In `pylon dev` an empty book gets demo reservations (functions/seedDemo.ts).
  // On a deploy the call returns without writing.
  useEffect(() => {
    void reportFailure("The demo reservations were not added", () => callFn("seedDemo", {})).catch(() => {});
  }, []);

  useEffect(() => {
    void loadSummary();
    // Load the counts again when the live marker set changes, when the
    // restaurant's day changes, and on the clock.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [liveKey, todayKey, clock]);

  const firstLive = useRef(true);
  useEffect(() => {
    // The list loads its first page itself. Later marker changes load it again.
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

  const live = (row: ReservationRow | null) => (row ? (list.rows?.find((r) => r.id === row.id) ?? row) : null);
  // When the reservation in the sheet or the cancel dialog is not in the
  // loaded rows, read it by id, so a change from another tab shows there too.
  // A reservation that no longer exists closes them. Only the newest read
  // counts. A refused read closes them and loads the dashboard again, which
  // shows the refusal. A failed read closes them and shows the error, so no
  // action runs on a reservation that was not read.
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
      if (!id || list.rows.some((r) => r.id === id)) continue;
      const close = () => set((cur) => (cur?.id === id ? null : cur));
      void callFn<ReservationResult>("reservationForOwner", { reservationId: id })
        .then((answer) => {
          if (mine !== detailGeneration.current) return;
          if (!answer.authorized) {
            close();
            void reload();
            return;
          }
          set((cur) => (cur?.id === id ? answer.reservation : cur));
        })
        .catch((err) => {
          if (mine !== detailGeneration.current) return;
          close();
          toast("The reservation did not load", { description: err instanceof Error ? err.message : undefined });
        });
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [list.rows, openedId, cancellingId]);
  const open = live(opened);
  const changeable = (row: ReservationRow) => row.status !== "cancelled" && !isPast(row, nowMs);
  // The live row, so the dialog closes when the reservation stops being
  // changeable, for example when another tab cancels it.
  const cancelTarget = live(cancelling);
  // A reservation that can no longer change leaves the cancel dialog, so it
  // is not read again on each reload.
  useEffect(() => {
    if (cancelTarget && !changeable(cancelTarget)) setCancelling(null);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [cancelTarget, nowMs]);
  const setStatus = (id: string, status: string) => {
    const patch = (row: ReservationRow | null) => (row?.id === id ? { ...row, status } : row);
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

  const confirmOne = (row: ReservationRow) =>
    whileBusy(row.id, async () => {
      await reportFailure("The reservation was not confirmed", () =>
        callFn("confirmReservation", { reservationId: row.id }),
      );
      setStatus(row.id, "confirmed");
      toast.success("Reservation confirmed", { description: `${row.customerName}, party of ${row.partySize}` });
    });
  const confirm = (row: ReservationRow) => void confirmOne(row).catch(() => {});

  const cancelOne = (row: ReservationRow) =>
    whileBusy(row.id, async () => {
      await reportFailure("The reservation was not cancelled", () =>
        callFn("cancelReservation", { reservationId: row.id }),
      );
      setStatus(row.id, "cancelled");
      toast.success("Reservation cancelled", { description: "The table is open on the site again." });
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
    <div className="flex min-h-screen flex-col bg-background text-foreground">
      <DashboardHeader brandName={siteConfig.brand.name} email={email} onSignOut={signOutAndLeave} />
      <main className="mx-auto flex w-full max-w-5xl flex-1 flex-col gap-10 px-6 py-10 sm:py-12">
        <div className="flex flex-col gap-3 sm:flex-row sm:items-end sm:justify-between">
          <div className="flex flex-col gap-3">
            <h1 className="font-display text-[2.75rem] font-medium leading-none tracking-[-0.01em] sm:text-[3.5rem]">
              Reservations
            </h1>
            <p className="max-w-lg text-[15px] leading-relaxed text-muted-foreground">
              A new reservation shows here when a guest books. When you cancel one, the table opens on the
              site again.
            </p>
          </div>
          <p className="flex items-center gap-2 text-[13px] text-muted-foreground">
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
            <StatCards stats={summary.stats} />
            <section aria-label="The book" className="flex flex-col gap-4">
              <DayStrip
                days={dayKeys.map((key) => ({ key, tables: summary.tablesByDay[key] ?? null }))}
                value={selectedKey}
                todayKey={todayKey}
                onChange={setDay}
              />
              {!list.rows ? (
                <Skeleton className="h-72" />
              ) : (
                <SeatingList
                  rows={list.rows}
                  tablesPerSlot={siteConfig.reservations.tablesPerSlot}
                  nowMs={nowMs}
                  busyIds={busyIds}
                  hasMore={list.hasMore}
                  loadingMore={list.loadingMore}
                  onShowMore={list.showMore}
                  onOpen={setOpened}
                  onConfirm={confirm}
                  onCancel={setCancelling}
                />
              )}
            </section>
            {!siteConfig.location.mapEmbedUrl ? <MapHint /> : null}
          </>
        )}
      </main>

      <ReservationSheet
        reservation={ready ? open : null}
        changeable={open ? !isPast(open, nowMs) : false}
        busy={open ? busyIds.has(open.id) : false}
        onOpenChange={(next) => {
          if (!next) setOpened(null);
        }}
        onConfirm={confirm}
        onCancel={setCancelling}
      />
      <CancelReservationDialog
        reservation={ready && cancelTarget && changeable(cancelTarget) ? cancelTarget : null}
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
          <Skeleton key={i} className="h-24" />
        ))}
      </div>
      <Skeleton className="h-20" />
      <Skeleton className="h-72" />
    </div>
  );
}
