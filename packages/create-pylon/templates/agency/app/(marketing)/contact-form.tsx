"use client";

import { useEffect } from "react";
import { callFn, db } from "@pylonsync/react";
import { EnsureGuest } from "@pylonsync/client";
import { ContactForm, type InquiryDraft } from "@/components/contact-form";
import { SlotsLine } from "@/components/slots-line";
import { bookingWindow } from "@/lib/agency";
import { siteConfig } from "@/lib/site.config";

// The live parts of the page. Both read the public Capacity row, which holds
// no personal data, with `db.useQuery("Capacity")`. When the owner books a
// project from the dashboard, the "N slots open" count drops in every open
// tab without a reload.
//
//   • <LiveSlots>      the hero line ("3 project slots open, Q4 2026").
//   • <ContactSection> the "start a project" form. submitInquiry is a public
//                      mutation, so it works for anonymous visitors. No client
//                      can read the Inquiry it writes.
//
// Both sit in <EnsureGuest>, which starts an anonymous guest session so the
// sync connection (and the live count) runs. That session cannot read the
// Inquiry table.

interface CapacityRow {
  id: string;
  label: string;
  openSlots: number;
  updatedAt: string;
}

/** Creates the Capacity row from the config on the first visit. The server ignores repeats. */
function useSeedCapacity() {
  useEffect(() => {
    // A visitor has no toast here, so a failure goes to the console.
    callFn("seedCapacity", {}).catch((error) => console.error("The capacity row did not load.", error));
  }, []);
}

export function LiveSlots() {
  return (
    <EnsureGuest fallback={<SlotsLine period="" />}>
      <LiveSlotsInner />
    </EnsureGuest>
  );
}

function LiveSlotsInner() {
  useSeedCapacity();
  const { data, loading } = db.useQuery<CapacityRow>("Capacity");
  const row = data[0];
  return (
    <SlotsLine
      openSlots={row?.openSlots}
      period={bookingWindow(row?.label ?? siteConfig.capacity.label, Date.now())}
      live={!loading}
    />
  );
}

const { contact } = siteConfig;

async function sendInquiry(draft: InquiryDraft) {
  try {
    await callFn<{ ok: boolean }>("submitInquiry", draft);
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    throw new Error(
      /valid email|INVALID_ARGS/i.test(message)
        ? "Enter a valid email address."
        : "The inquiry did not send. Try again in one minute.",
    );
  }
}

export function ContactSection() {
  return (
    <EnsureGuest
      fallback={
        <ContactForm
          disabled
          projectTypes={contact.projectTypes}
          budgets={contact.budgets}
          confirmation={contact.confirmationMessage}
          onSubmit={sendInquiry}
        />
      }
    >
      <LiveContactForm />
    </EnsureGuest>
  );
}

function LiveContactForm() {
  useSeedCapacity();
  const { data } = db.useQuery<CapacityRow>("Capacity");
  const row = data[0];
  return (
    <ContactForm
      projectTypes={contact.projectTypes}
      budgets={contact.budgets}
      confirmation={contact.confirmationMessage}
      bookedOut={row && row.openSlots <= 0 ? { period: bookingWindow(row.label, Date.now()) } : undefined}
      onSubmit={sendInquiry}
    />
  );
}
