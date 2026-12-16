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
import { BookingTabs } from "@/components/dashboard/booking-tabs";
import { BookingSheet } from "@/components/dashboard/booking-sheet";
import { CancelBookingDialog } from "@/components/dashboard/cancel-booking-dialog";
import { OwnerOnly } from "@/components/dashboard/owner-only";
import { MapHint } from "@/components/dashboard/map-hint";
import { siteConfig } from "@/lib/site.config";
import { bookingStats, bookingsByTab, isChangeable, type BookingTab } from "@/lib/bookings-view";
import type { BookingRow, OwnerBookingsResult } from "@/lib/booking";

// The owner's bookings. The list updates live through the SAME public
// BookedSlot projection the picker reads: `db.useQuery("BookedSlot")`
// re-renders when a slot is taken or freed in any tab, and that change loads
// `bookingsForOwner` again. So new bookings and cancellations show without a
// reload, and customer details travel only through that owner-only call.
export function DashboardView({ email }: { email: string }) {
  const { signOut } = useAuth();
  const { data: slotRows } = db.useQuery<{ id: string }>("BookedSlot");
  const liveKey = slotRows.length;

  const [bookings, setBookings] = useState<BookingRow[] | null>(null);
  const [denied, setDenied] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [tab, setTab] = useState<BookingTab>("upcoming");
  const [openId, setOpenId] = useState<string | null>(null);
  const [cancelling, setCancelling] = useState<BookingRow | null>(null);

  async function load() {
    try {
      const result = await callFn<OwnerBookingsResult>("bookingsForOwner", {});
      if (!result.authorized) {
        setDenied(true);
        return;
      }
      setBookings(result.bookings);
      setDenied(false);
      setError(null);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  // In `pylon dev` an empty booking book gets demo appointments
  // (functions/seedDemo.ts). On a deploy the call returns without writing.
  useEffect(() => {
    void reportFailure("The demo bookings were not added", () => callFn("seedDemo", {})).catch(() => {});
  }, []);

  useEffect(() => {
    void load();
    // Load again whenever the live booked-slot set changes.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [liveKey]);

  const nowMs = Date.now();
  const tabs = bookingsByTab(bookings ?? [], nowMs);
  const open = bookings?.find((b) => b.id === openId) ?? null;
  // The live row, so the dialog closes when the booking stops being
  // changeable, for example when another tab cancels it.
  const cancelTarget = bookings?.find((b) => b.id === cancelling?.id) ?? null;

  async function confirmOne(booking: BookingRow) {
    setBusyId(booking.id);
    try {
      await reportFailure("The booking was not confirmed", () => callFn("confirmBooking", { bookingId: booking.id }));
      toast.success("Booking confirmed", { description: booking.customerName });
    } finally {
      setBusyId(null);
      // Load again after a failure too: another tab may have cancelled it.
      await load();
    }
  }
  const confirm = (booking: BookingRow) => void confirmOne(booking).catch(() => {});

  async function cancelOne(booking: BookingRow) {
    setBusyId(booking.id);
    try {
      await reportFailure("The booking was not cancelled", () => callFn("cancelBooking", { bookingId: booking.id }));
      toast.success("Booking cancelled", { description: "The time is open on the booking page again." });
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

        {denied ? (
          <OwnerOnly email={email} />
        ) : error ? (
          <Alert variant="destructive">
            <AlertDescription>{error}</AlertDescription>
          </Alert>
        ) : !bookings ? (
          <DashboardSkeleton />
        ) : (
          <>
            <StatCards stats={bookingStats(bookings, siteConfig.services.items, nowMs)} />
            <BookingTabs
              tab={tab}
              onTabChange={setTab}
              tabs={tabs}
              services={siteConfig.services.items}
              busyId={busyId}
              onOpen={(booking) => setOpenId(booking.id)}
              onConfirm={confirm}
              onCancel={setCancelling}
            />
            {!siteConfig.location.mapEmbedUrl ? <MapHint /> : null}
          </>
        )}
      </main>

      <BookingSheet
        booking={open}
        service={siteConfig.services.items.find((s) => s.slug === open?.serviceSlug)}
        busy={busyId === open?.id}
        onOpenChange={(next) => {
          if (!next) setOpenId(null);
        }}
        onConfirm={confirm}
        onCancel={setCancelling}
      />
      <CancelBookingDialog
        booking={cancelTarget && isChangeable(cancelTarget) ? cancelTarget : null}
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
