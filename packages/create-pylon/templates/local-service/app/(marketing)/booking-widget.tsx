"use client";

import { useEffect, useMemo, useRef, useState } from "react";
import { db, callFn } from "@pylonsync/react";
import { EnsureGuest } from "@pylonsync/client";
import { Separator } from "@/components/ui/separator";
import { Skeleton } from "@/components/ui/skeleton";
import { ServicePicker } from "@/components/booking/service-picker";
import { DayPicker } from "@/components/booking/day-picker";
import { SlotGrid, SlotGridSkeleton } from "@/components/booking/slot-grid";
import { BookingForm, useBookingFormState, type BookingDraft } from "@/components/booking/booking-form";
import { BookingConfirmation } from "@/components/booking/booking-confirmation";
import { siteConfig } from "@/lib/site.config";
import { businessDayKey, slotsForDay, weekdayOf, type Slot } from "@/lib/slots";
import { ZoneNote } from "@/components/booking/zone-note";

// The live booking picker. It subscribes to the public, PII-free `BookedSlot`
// projection with `db.useQuery`, so a time booked in any tab greys out in
// every open page. The server checks the slot again at insert time, so two
// visitors who book the same time at once cannot both get it.
//
// <EnsureGuest> opens the sync connection for anonymous visitors. The guest
// session holds no PII, and the Booking table stays unreadable to it: the
// picker reads only busy time ranges.

interface BookedSlotRow {
  id: string;
  serviceSlug: string;
  startsAt: string;
  endsAt: string;
}

export function BookingWidget() {
  return (
    <EnsureGuest fallback={<PickerSkeleton />}>
      <Picker />
    </EnsureGuest>
  );
}

function Picker() {
  const { services, booking } = siteConfig;
  const { data: busyRows, loading } = db.useQuery<BookedSlotRow>("BookedSlot");

  // In `pylon dev` an empty booking book gets demo appointments
  // (functions/seedDemo.ts), which show here as booked times. The call goes
  // out only when no time is booked, so a live site with bookings never makes it.
  const empty = !loading && busyRows.length === 0;
  const seedSent = useRef(false);
  useEffect(() => {
    if (!empty || seedSent.current) return;
    seedSent.current = true;
    // A visitor has nothing to do about a failed demo seed, so it goes to the
    // console for the developer.
    void callFn("seedDemo", {}).catch((err: unknown) => console.warn("seedDemo failed", err));
  }, [empty]);

  // "Now" is read once, so the day list and the grid do not change between renders.
  const [nowMs] = useState(() => Date.now());

  const openDays = useMemo(() => {
    const days: string[] = [];
    const shortest = Math.min(...services.items.map((s) => s.durationMin));
    for (let i = 0; i < booking.daysAhead; i++) {
      const key = businessDayKey(i, nowMs, booking.timeZone);
      const hrs = booking.hours[weekdayOf(key)];
      if (!hrs) continue;
      // Today drops out once no start time is far enough ahead to book.
      if (i === 0) {
        const left = slotsForDay({
          dayISODate: key,
          open: hrs.open,
          close: hrs.close,
          timeZone: booking.timeZone,
          slotMinutes: booking.slotMinutes,
          durationMin: shortest,
          leadTimeHours: booking.leadTimeHours,
          busy: [],
          nowMs,
        }).some((s) => s.state !== "past");
        if (!left) continue;
      }
      days.push(key);
    }
    return days;
  }, [booking.daysAhead, booking.hours, booking.timeZone, booking.slotMinutes, booking.leadTimeHours, services.items, nowMs]);

  const [serviceSlug, setServiceSlug] = useState(services.items[0]?.slug ?? "");
  const [day, setDay] = useState(openDays[0] ?? "");
  const [selected, setSelected] = useState<Slot | null>(null);
  // The booked slot is kept apart from `selected`, so the confirmation stays
  // after the live update marks that slot as taken.
  const [confirmed, setConfirmed] = useState<{ startsAt: string; serviceName: string } | null>(null);
  // The form's details and request state stay here, so a new time keeps the
  // details until a booking goes through. The service, day and time are
  // locked while a request runs.
  const form = useBookingFormState();
  const locked = form.pending;

  const service = services.items.find((s) => s.slug === serviceSlug) ?? services.items[0];

  const slots = useMemo(() => {
    if (!service || !day) return [];
    const hrs = booking.hours[weekdayOf(day)];
    if (!hrs) return [];
    return slotsForDay({
      dayISODate: day,
      open: hrs.open,
      close: hrs.close,
      timeZone: booking.timeZone,
      slotMinutes: booking.slotMinutes,
      durationMin: service.durationMin,
      leadTimeHours: booking.leadTimeHours,
      busy: busyRows.map((b) => ({ startsAt: b.startsAt, endsAt: b.endsAt })),
      nowMs,
    });
    // busyRows changes identity on every sync push, so the grid recomputes live.
  }, [service, day, booking, busyRows, nowMs]);

  // Someone else booked the chosen time while this visitor filled in the
  // form: clear the choice. A slot this visitor booked is in `confirmed`.
  const selectedStillFree = selected && slots.find((s) => s.startsAt === selected.startsAt)?.available;
  // A running request keeps its time: the visitor's own booking also marks it taken.
  useEffect(() => {
    if (selected && !selectedStillFree && !locked) setSelected(null);
  }, [selected, selectedStillFree, locked]);

  function reset() {
    setSelected(null);
    setConfirmed(null);
    form.setError(null);
  }

  async function book(draft: BookingDraft): Promise<string | null> {
    if (!selected || !service) return "Pick a time first.";
    try {
      const res = await callFn<{ ok: boolean; reason?: string }>("createBooking", {
        serviceSlug: service.slug,
        startsAt: selected.startsAt,
        customerName: draft.name,
        customerEmail: draft.email,
        customerPhone: draft.phone || undefined,
      });
      if (res.ok) {
        setConfirmed({ startsAt: selected.startsAt, serviceName: service.name });
        setSelected(null);
        // The next booking can be for someone else, on a shared device.
        form.clear();
        return null;
      }
      if (res.reason === "taken") {
        setSelected(null);
        return "Someone booked that time first. Pick another time.";
      }
      if (res.reason === "past") return "That time is too soon. Pick a later time.";
      if (res.reason === "closed") return "The shop is closed at that time. Pick another time.";
      return "The shop could not book that time. Pick another time.";
    } catch (err) {
      return /valid email|name/i.test(err instanceof Error ? err.message : "")
        ? "Check your name and email."
        : "The booking failed. Try again.";
    }
  }

  return (
    <div className="flex min-w-0 flex-col gap-5 border border-ink bg-cream p-5 text-ink sm:p-7">
      <ServicePicker
        services={services.items}
        value={serviceSlug}
        disabled={locked}
        onChange={(slug) => {
          setServiceSlug(slug);
          reset();
        }}
      />
      <DayPicker
        days={openDays}
        value={day}
        disabled={locked}
        onChange={(next) => {
          setDay(next);
          reset();
        }}
      />
      <Separator className="bg-ink/40" />
      <ZoneNote timeZone={booking.timeZone} className="-mb-2" />
      {loading ? (
        <SlotGridSkeleton />
      ) : (
        <SlotGrid
          slots={slots}
          selected={selected?.startsAt ?? null}
          disabled={locked}
          onSelect={(slot) => {
            setConfirmed(null);
            form.setError(null);
            setSelected(slot);
          }}
        />
      )}

      {confirmed ? (
        <BookingConfirmation
          serviceName={confirmed.serviceName}
          startsAt={confirmed.startsAt}
          message={booking.confirmationMessage}
          onBookAnother={reset}
        />
      ) : selected && service ? (
        <BookingForm
          serviceName={service.name}
          startsAt={selected.startsAt}
          onChange={() => {
            form.setError(null);
            setSelected(null);
          }}
          onSubmit={book}
          state={form}
        />
      ) : null}
    </div>
  );
}

function PickerSkeleton() {
  return (
    <div className="flex flex-col gap-5 border border-ink bg-cream p-5 sm:p-7">
      <div className="flex flex-wrap gap-2">
        {[0, 1, 2, 3].map((i) => (
          <Skeleton key={i} className="h-8 w-32 bg-ink/10" />
        ))}
      </div>
      <div className="flex gap-2">
        {[0, 1, 2, 3, 4].map((i) => (
          <Skeleton key={i} className="h-14 w-16 bg-ink/10" />
        ))}
      </div>
      <SlotGridSkeleton />
    </div>
  );
}
