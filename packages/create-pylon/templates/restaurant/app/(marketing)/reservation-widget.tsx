"use client";

import { useEffect, useMemo, useRef, useState } from "react";
import { db, callFn } from "@pylonsync/react";
import { EnsureGuest } from "@pylonsync/client";
import { Separator } from "@/components/ui/separator";
import { Skeleton } from "@/components/ui/skeleton";
import { DayPicker } from "@/components/reservation/day-picker";
import { PartyPicker } from "@/components/reservation/party-picker";
import { SeatingGrid, SeatingGridSkeleton, type Seating } from "@/components/reservation/seating-grid";
import {
  ReservationForm,
  useReservationFormState,
  type ReservationDraft,
} from "@/components/reservation/reservation-form";
import { ReservationConfirmation } from "@/components/reservation/reservation-confirmation";
import { siteConfig } from "@/lib/site.config";
import { businessDayKey, seatingsForDay, weekdayOf } from "@/lib/slots";
import { ZoneNote } from "@/components/reservation/zone-note";

// The live reservation picker. It subscribes to the public, PII-free
// `ReservationSlot` markers with `db.useQuery` and counts them per seating,
// so "4 left" goes down, and a seating shows "Full" on every open page, when
// the last table goes. The server counts again at insert time (under a
// per-seating lock), so two parties cannot both get the last table.
//
// <EnsureGuest> opens the sync connection for anonymous visitors. The guest
// session holds no PII and cannot read the Reservation table: the picker
// reads only seating times.

interface SlotMarker {
  id: string;
  startsAt: string;
}

export function ReservationWidget() {
  return (
    <EnsureGuest fallback={<PickerSkeleton />}>
      <Picker />
    </EnsureGuest>
  );
}

function Picker() {
  const cfg = siteConfig.reservations;
  const { data: markers, loading } = db.useQuery<SlotMarker>("ReservationSlot");

  // In `pylon dev` an empty book gets demo reservations (functions/seedDemo.ts),
  // which show here as taken tables. The call goes out only when no table is
  // taken, so a live site with reservations never makes it.
  const empty = !loading && markers.length === 0;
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
    for (let i = 0; i < cfg.daysAhead; i++) {
      const key = businessDayKey(i, nowMs, cfg.timeZone);
      const hrs = cfg.hours[weekdayOf(key)];
      if (!hrs) continue;
      // Today drops out once no seating is far enough ahead to reserve.
      if (i === 0) {
        const left = seatingsForDay({
          dayISODate: key,
          open: hrs.open,
          close: hrs.close,
          timeZone: cfg.timeZone,
          slotMinutes: cfg.slotMinutes,
          leadTimeHours: cfg.leadTimeHours,
          nowMs,
        }).some((s) => !s.past);
        if (!left) continue;
      }
      days.push(key);
    }
    return days;
  }, [cfg.daysAhead, cfg.hours, cfg.timeZone, cfg.slotMinutes, cfg.leadTimeHours, nowMs]);

  const [day, setDay] = useState(openDays[0] ?? "");
  const [party, setParty] = useState(2);
  const [selected, setSelected] = useState<string | null>(null);
  // The reserved seating is kept apart from `selected`, so the confirmation
  // stays after the live update counts that table as taken.
  const [confirmed, setConfirmed] = useState<{ startsAt: string; party: number } | null>(null);
  // The form's details and request state stay here, so a new seating keeps
  // the details. The day, party and seating are locked while a request runs.
  const form = useReservationFormState();
  const locked = form.pending;

  const takenByTime = useMemo(() => {
    const counts = new Map<string, number>();
    for (const row of markers) counts.set(row.startsAt, (counts.get(row.startsAt) ?? 0) + 1);
    return counts;
  }, [markers]);

  const seatings = useMemo<Seating[]>(() => {
    if (!day) return [];
    const hrs = cfg.hours[weekdayOf(day)];
    if (!hrs) return [];
    return seatingsForDay({
      dayISODate: day,
      open: hrs.open,
      close: hrs.close,
      timeZone: cfg.timeZone,
      slotMinutes: cfg.slotMinutes,
      leadTimeHours: cfg.leadTimeHours,
      nowMs,
    })
      .filter((s) => !s.past)
      .map((s) => {
        const remaining = Math.max(0, cfg.tablesPerSlot - (takenByTime.get(s.startsAt) ?? 0));
        return { startsAt: s.startsAt, remaining, available: remaining > 0 };
      });
  }, [day, cfg, takenByTime, nowMs]);

  // The chosen seating filled up while the guest typed: clear the choice. A
  // running request keeps its seating: the guest's own table also counts as taken.
  const selectedStillFree = selected ? seatings.find((s) => s.startsAt === selected)?.available : false;
  useEffect(() => {
    if (selected && !selectedStillFree && !locked) setSelected(null);
  }, [selected, selectedStillFree, locked]);

  function reset() {
    setSelected(null);
    setConfirmed(null);
    form.setError(null);
  }

  async function reserve(draft: ReservationDraft): Promise<string | null> {
    if (!selected) return "Pick a seating first.";
    try {
      const res = await callFn<{ ok: boolean; reason?: string }>("createReservation", {
        startsAt: selected,
        partySize: party,
        customerName: draft.name,
        customerEmail: draft.email,
        customerPhone: draft.phone || undefined,
        notes: draft.notes || undefined,
      });
      if (res.ok) {
        setConfirmed({ startsAt: selected, party });
        setSelected(null);
        // The next reservation can be for someone else, on a shared device.
        form.clear();
        return null;
      }
      if (res.reason === "full") {
        setSelected(null);
        return "That seating is now full. Pick another time.";
      }
      if (res.reason === "past") return "That seating is too soon. Pick a later time.";
      if (res.reason === "party") return "For a party that size, call the restaurant.";
      if (res.reason === "closed") return "The restaurant is closed at that time. Pick another time.";
      return "The restaurant could not reserve that seating. Pick another time.";
    } catch (err) {
      return /valid email|name/i.test(err instanceof Error ? err.message : "")
        ? "Check your name and email."
        : "The reservation failed. Try again.";
    }
  }

  return (
    <div className="flex min-w-0 flex-col gap-5 rounded-2xl border bg-card p-5 shadow-sm sm:p-7">
      <DayPicker
        days={openDays}
        value={day}
        disabled={locked}
        onChange={(next) => {
          setDay(next);
          reset();
        }}
      />
      <PartyPicker max={cfg.maxPartySize} value={party} disabled={locked} onChange={setParty} />
      <Separator />
      <ZoneNote timeZone={cfg.timeZone} className="-mb-2" />
      {loading ? (
        <SeatingGridSkeleton />
      ) : (
        <SeatingGrid
          seatings={seatings}
          closed={!cfg.hours[weekdayOf(day)]}
          selected={selected}
          disabled={locked}
          onSelect={(startsAt) => {
            setConfirmed(null);
            form.setError(null);
            setSelected(startsAt);
          }}
        />
      )}

      {confirmed ? (
        <ReservationConfirmation
          party={confirmed.party}
          startsAt={confirmed.startsAt}
          message={cfg.confirmationMessage}
          onReserveAnother={reset}
        />
      ) : selected ? (
        <ReservationForm
          party={party}
          startsAt={selected}
          onChange={() => {
            form.setError(null);
            setSelected(null);
          }}
          onSubmit={reserve}
          state={form}
        />
      ) : null}
    </div>
  );
}

function PickerSkeleton() {
  return (
    <div className="flex flex-col gap-5 rounded-2xl border bg-card p-5 sm:p-7">
      <div className="flex gap-2">
        {[0, 1, 2, 3, 4].map((i) => (
          <Skeleton key={i} className="h-14 w-16" />
        ))}
      </div>
      <Skeleton className="h-8 w-72 max-w-full" />
      <SeatingGridSkeleton />
    </div>
  );
}
