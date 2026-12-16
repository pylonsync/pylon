"use client";

import { useEffect, useState } from "react";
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
import { localDateKey } from "@/lib/slots";
import { bookStats, isPast, openDays } from "@/lib/reservations-view";
import type { OwnerReservationsResult, ReservationRow } from "@/lib/reservation";

// The owner's reservations. The book updates live through the SAME public
// ReservationSlot markers the picker reads: `db.useQuery` re-renders when a
// table is taken or freed in any tab, and that change loads
// `reservationsForOwner` again. Guest details travel only through that
// owner-only call.
export function DashboardView({ email }: { email: string }) {
  const { signOut } = useAuth();
  const { data: markers } = db.useQuery<{ id: string }>("ReservationSlot");
  const liveKey = markers.length;

  const [reservations, setReservations] = useState<ReservationRow[] | null>(null);
  const [denied, setDenied] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [day, setDay] = useState<string | null>(null);
  const [openId, setOpenId] = useState<string | null>(null);
  const [cancelling, setCancelling] = useState<ReservationRow | null>(null);

  async function load() {
    try {
      const result = await callFn<OwnerReservationsResult>("reservationsForOwner", {});
      if (!result.authorized) {
        setDenied(true);
        return;
      }
      setReservations(result.reservations);
      setDenied(false);
      setError(null);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  // In `pylon dev` an empty book gets demo reservations (functions/seedDemo.ts).
  // On a deploy the call returns without writing.
  useEffect(() => {
    void reportFailure("The demo reservations were not added", () => callFn("seedDemo", {})).catch(() => {});
  }, []);

  useEffect(() => {
    void load();
    // Load again whenever the live marker set changes.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [liveKey]);

  const nowMs = Date.now();
  const todayKey = localDateKey(0, nowMs);
  const days = openDays(reservations ?? [], siteConfig.reservations.hours, nowMs);
  const selected = days.find((d) => d.key === day) ?? days[0];
  const open = reservations?.find((r) => r.id === openId) ?? null;
  const changeable = (row: ReservationRow) => row.status !== "cancelled" && !isPast(row, nowMs);
  // The live row, so the dialog closes when the reservation stops being
  // changeable, for example when another tab cancels it.
  const cancelTarget = reservations?.find((r) => r.id === cancelling?.id) ?? null;

  async function confirmOne(row: ReservationRow) {
    setBusyId(row.id);
    try {
      await reportFailure("The reservation was not confirmed", () =>
        callFn("confirmReservation", { reservationId: row.id }),
      );
      toast.success("Reservation confirmed", { description: `${row.customerName}, party of ${row.partySize}` });
    } finally {
      setBusyId(null);
      // Load again after a failure too: another tab may have cancelled it.
      await load();
    }
  }
  const confirm = (row: ReservationRow) => void confirmOne(row).catch(() => {});

  async function cancelOne(row: ReservationRow) {
    setBusyId(row.id);
    try {
      await reportFailure("The reservation was not cancelled", () =>
        callFn("cancelReservation", { reservationId: row.id }),
      );
      toast.success("Reservation cancelled", { description: "The table is open on the site again." });
    } finally {
      setBusyId(null);
      await load();
    }
  }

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

        {denied ? (
          <OwnerOnly email={email} />
        ) : error ? (
          <Alert variant="destructive">
            <AlertDescription>{error}</AlertDescription>
          </Alert>
        ) : !reservations ? (
          <DashboardSkeleton />
        ) : (
          <>
            <StatCards stats={bookStats(reservations, nowMs)} />
            <section aria-label="The book" className="flex flex-col gap-4">
              <DayStrip days={days} value={selected?.key ?? ""} todayKey={todayKey} onChange={setDay} />
              {selected ? (
                <SeatingList
                  rows={selected.rows}
                  tablesPerSlot={siteConfig.reservations.tablesPerSlot}
                  nowMs={nowMs}
                  busyId={busyId}
                  onOpen={(row) => setOpenId(row.id)}
                  onConfirm={confirm}
                  onCancel={setCancelling}
                />
              ) : null}
            </section>
            {!siteConfig.location.mapEmbedUrl ? <MapHint /> : null}
          </>
        )}
      </main>

      <ReservationSheet
        reservation={open}
        changeable={open ? !isPast(open, nowMs) : false}
        busy={busyId === open?.id}
        onOpenChange={(next) => {
          if (!next) setOpenId(null);
        }}
        onConfirm={confirm}
        onCancel={setCancelling}
      />
      <CancelReservationDialog
        reservation={cancelTarget && changeable(cancelTarget) ? cancelTarget : null}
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
