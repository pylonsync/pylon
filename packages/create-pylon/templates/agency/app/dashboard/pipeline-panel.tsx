"use client";

import { useEffect, useState } from "react";
import { callFn, db } from "@pylonsync/react";
import { Inbox, Pencil } from "lucide-react";
import { Button } from "@/components/ui/button";
import { toast } from "@/components/ui/toast";
import { reportFailure } from "@/lib/report-failure";
import { EmptyState } from "@/components/empty-state";
import { AvailabilityDialog, type Availability } from "@/components/studio/availability-dialog";
import { FilterTabs } from "@/components/studio/filter-tabs";
import { InquiryList } from "@/components/studio/inquiry-list";
import { PageHeader } from "@/components/studio/page-header";
import { PanelSkeleton } from "@/components/studio/panel-skeleton";
import { StatCards } from "@/components/studio/stat-cards";
import { bookingWindow, type InquiryRow, type OwnerInquiriesResult } from "@/lib/agency";
import { INQUIRY_STATUS, type InquiryStatus } from "@/lib/studio";

interface CapacityRow {
  id: string;
  label: string;
  openSlots: number;
  updatedAt: string;
}

type Filter = InquiryStatus | "all";

const EMPTY: Record<Filter, string> = {
  new: "New leads show here when someone sends the contact form.",
  booked: "Booked leads show here.",
  declined: "Declined leads show here.",
  all: "Leads show here when someone sends the contact form.",
};

/**
 * `/dashboard`: leads and availability. The public Capacity row is a live
 * query, so the open-slot count changes in every tab at once. Leads are
 * private and load through the owner-only `inquiriesForOwner`, again each
 * time the capacity changes (which is when a lead is booked or released).
 */
export function PipelinePanel() {
  const { data: caps } = db.useQuery<CapacityRow>("Capacity");
  const cap = caps[0];
  const liveKey = `${cap?.openSlots ?? "?"}:${cap?.label ?? ""}`;
  const [inquiries, setInquiries] = useState<InquiryRow[] | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [filter, setFilter] = useState<Filter>("new");
  const [editing, setEditing] = useState(false);

  async function load() {
    const result = await callFn<OwnerInquiriesResult>("inquiriesForOwner", {});
    if (result.authorized) setInquiries(result.inquiries);
  }

  useEffect(() => {
    void reportFailure("The leads did not load", load).catch(() => {});
  }, [liveKey]);

  async function act(inquiry: InquiryRow, fn: "bookInquiry" | "declineInquiry") {
    setBusyId(inquiry.id);
    try {
      await reportFailure("The lead did not change", async () => {
        await callFn(fn, { inquiryId: inquiry.id });
        await load();
        if (fn === "bookInquiry") toast(`${inquiry.name} is booked`, { description: "The site shows one less open slot." });
        else if (inquiry.status === "booked") toast(`${inquiry.name} is released`, { description: "The slot is open again." });
        else toast(`${inquiry.name} is declined`);
      });
    } finally {
      setBusyId(null);
    }
  }

  function saveAvailability(changes: Partial<Availability>) {
    return reportFailure("Availability did not save", async () => {
      if (changes.label !== undefined || changes.openSlots !== undefined) await callFn("setCapacity", changes);
      toast("Availability saved", { description: "The site shows the new count now." });
    });
  }

  if (!inquiries) return <PanelSkeleton />;

  const defaultWindow = bookingWindow("", Date.now());
  const count = (status: InquiryStatus) => inquiries.filter((i) => i.status === status).length;
  const list = (rows: InquiryRow[], key: Filter) =>
    rows.length ? (
      <InquiryList
        inquiries={rows}
        busyId={busyId}
        onBook={(inquiry) => void act(inquiry, "bookInquiry").catch(() => {})}
        onDecline={(inquiry) => void act(inquiry, "declineInquiry").catch(() => {})}
      />
    ) : (
      <EmptyState className="border" icon={<Inbox />} title="No leads" description={EMPTY[key]} />
    );

  return (
    <>
      <PageHeader title="Pipeline" description="Leads from the contact form. Booking a lead lowers the open-slot count on the site." live />
      <div className="flex flex-col gap-8 p-4 md:p-8">
        <StatCards
          stats={[
            {
              label: "Open slots",
              value: String(cap?.openSlots ?? 0),
              hint: bookingWindow(cap?.label, Date.now()),
              action: (
                <Button variant="ghost" size="icon-sm" aria-label="Edit availability" onClick={() => setEditing(true)}>
                  <Pencil />
                </Button>
              ),
            },
            { label: "New leads", value: String(count("new")) },
            { label: "Booked", value: String(count("booked")) },
          ]}
        />
        <FilterTabs<Filter>
          label="Leads"
          value={filter}
          onValueChange={setFilter}
          tabs={[
            ...(Object.keys(INQUIRY_STATUS) as InquiryStatus[]).map((status) => ({
              value: status,
              label: INQUIRY_STATUS[status].label,
              count: count(status),
              content: list(
                inquiries.filter((i) => i.status === status),
                status,
              ),
            })),
            { value: "all" as const, label: "All", count: inquiries.length, content: list(inquiries, "all") },
          ]}
        />
      </div>
      <AvailabilityDialog
        open={editing}
        current={{ label: cap?.label ?? "", openSlots: cap?.openSlots ?? 0 }}
        defaultWindow={defaultWindow}
        onOpenChange={setEditing}
        onSave={saveAvailability}
      />
    </>
  );
}
