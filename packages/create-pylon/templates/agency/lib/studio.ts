// The back-office rules: status names, invoice totals, and the line-item
// drafts the invoice form edits. Pure, so tests run without a server.

import { INVOICE_NUMBER_MAX, parseLineItems, type ClientRow, type InvoiceLineItem, type InvoiceRow, type ProjectRow } from "./agency";

export interface Option<T extends string = string> {
  value: T;
  label: string;
}

export type InquiryStatus = "new" | "booked" | "declined";
export type ClientStatus = "prospect" | "active" | "past";
export type InvoiceStatus = "draft" | "sent" | "paid" | "overdue";

/** The dot color for a status. The badge itself stays neutral. */
export type StatusTone = "amber" | "green" | "blue" | "red" | "gray";

export const INQUIRY_STATUS: Record<InquiryStatus, { label: string; tone: StatusTone }> = {
  new: { label: "New lead", tone: "amber" },
  booked: { label: "Booked", tone: "green" },
  declined: { label: "Declined", tone: "gray" },
};

export const CLIENT_STATUS: Record<ClientStatus, { label: string; tone: StatusTone }> = {
  prospect: { label: "Prospect", tone: "blue" },
  active: { label: "Active", tone: "green" },
  past: { label: "Past", tone: "gray" },
};

export const INVOICE_STATUS: Record<InvoiceStatus, { label: string; tone: StatusTone }> = {
  draft: { label: "Draft", tone: "gray" },
  sent: { label: "Sent", tone: "blue" },
  paid: { label: "Paid", tone: "green" },
  overdue: { label: "Overdue", tone: "red" },
};

const options = <T extends string>(map: Record<T, { label: string }>): Option<T>[] =>
  (Object.keys(map) as T[]).map((value) => ({ value, label: map[value].label }));

export const CLIENT_STATUS_OPTIONS = options(CLIENT_STATUS);
export const INVOICE_STATUS_OPTIONS = options(INVOICE_STATUS);

/** The label and tone for any status, with a neutral fallback for an unknown one. */
export function statusInfo(
  map: Record<string, { label: string; tone: StatusTone }>,
  status: string,
): { label: string; tone: StatusTone } {
  return map[status] ?? { label: status, tone: "gray" };
}

/** True when an invoice is sent and not paid yet. */
export function isOutstanding(invoice: Pick<InvoiceRow, "status">): boolean {
  return invoice.status === "sent" || invoice.status === "overdue";
}

export function invoiceTotals(invoices: InvoiceRow[]): { paid: number; outstanding: number } {
  let paid = 0;
  let outstanding = 0;
  for (const invoice of invoices) {
    if (invoice.status === "paid") paid += invoice.amountCents;
    else if (isOutstanding(invoice)) outstanding += invoice.amountCents;
  }
  return { paid, outstanding };
}

// The "INV-" prefix and these digits fill INVOICE_NUMBER_MAX characters.
const SEQUENCE_END = 10n ** BigInt(INVOICE_NUMBER_MAX - "INV-".length);

/**
 * The next free number in the INV-001 sequence. When the number after the
 * highest one is too long to save, it is the lowest free number instead.
 */
export function nextInvoiceNumber(invoices: Pick<InvoiceRow, "number">[]): string {
  // BigInt keeps every digit of a long number such as INV-20261216000000000.
  const taken = new Set<bigint>();
  let max = BigInt(invoices.length);
  for (const { number } of invoices) {
    const match = /^INV-(\d+)$/.exec(number.trim());
    if (!match) continue;
    const value = BigInt(match[1]);
    taken.add(value);
    if (value > max) max = value;
  }
  let next = max + 1n;
  if (next >= SEQUENCE_END) {
    next = 1n;
    while (taken.has(next)) next += 1n;
  }
  return `INV-${String(next).padStart(3, "0")}`;
}

/** The message after the owner features a project or removes it from the homepage. */
export function featureMessage(project: Pick<ProjectRow, "title" | "published">, selected: boolean): string {
  if (!selected) return `${project.title} is removed from the homepage`;
  return project.published
    ? `${project.title} is on the homepage`
    : `${project.title} is featured. It shows on the homepage when you publish it.`;
}

/** Projects in the order the homepage shows them. */
export function orderedProjects(projects: ProjectRow[]): ProjectRow[] {
  return [...projects].sort((a, b) => a.order - b.order || a.createdAt.localeCompare(b.createdAt));
}

export function clientLabel(client: Pick<ClientRow, "name" | "company">): string {
  return client.company ? `${client.name}, ${client.company}` : client.name;
}

/** One line in the invoice form: strings while the owner types. */
export interface ItemDraft {
  description: string;
  quantity: string;
  /** Dollars, as typed. */
  unit: string;
}

export const EMPTY_ITEM: ItemDraft = { description: "", quantity: "1", unit: "" };

/** The form's lines for an invoice. An invoice with no lines gets one line at its total. */
export function initialItems(invoice: InvoiceRow | null): ItemDraft[] {
  const parsed = invoice ? parseLineItems(invoice.lineItems) : [];
  if (parsed.length > 0) {
    return parsed.map((item) => ({
      description: item.description,
      quantity: String(item.quantity),
      unit: (item.unitCents / 100).toFixed(2),
    }));
  }
  if (invoice && invoice.amountCents > 0) {
    return [{ description: "Services", quantity: "1", unit: (invoice.amountCents / 100).toFixed(2) }];
  }
  return [{ ...EMPTY_ITEM }];
}

/**
 * Read a plain decimal: digits with commas between groups of three, and an
 * optional decimal part. "1,240.5" is 1240.5; "1,5", "1.2.3" and "8%5" are null.
 */
export function readDecimal(input: string): number | null {
  const text = input.trim();
  if (!/^(?:\d{1,3}(?:,\d{3})+|\d+)(?:\.\d*)?$|^\.\d+$/.test(text)) return null;
  const value = Number(text.replaceAll(",", ""));
  return Number.isFinite(value) ? value : null;
}

/** Read a whole number such as "12". "2.5", "-1" and "1,5" are null. */
export function readWholeNumber(input: string): number | null {
  const text = input.trim();
  if (!/^\d+$/.test(text)) return null;
  const value = Number(text);
  return Number.isSafeInteger(value) ? value : null;
}

/** A price such as "1,500.50" in cents. An empty price is 0. */
function readPriceCents(input: string): number | null {
  if (input.trim() === "") return 0;
  const value = readDecimal(input.replace(/^\s*\$/, ""));
  return value === null ? null : Math.round(value * 100);
}

const isBlank = (draft: ItemDraft) => draft.description.trim() === "" && draft.unit.trim() === "";

/** A line as numbers. A quantity or a price that is not a number counts as 0. */
export function draftToItem(draft: ItemDraft): InvoiceLineItem {
  return {
    description: draft.description.trim(),
    quantity: readDecimal(draft.quantity) ?? 0,
    unitCents: readPriceCents(draft.unit) ?? 0,
  };
}

/** The first line with a quantity or a price that is not a number, as a message. */
export function lineItemsProblem(drafts: ItemDraft[]): string | null {
  for (const [index, draft] of drafts.entries()) {
    if (isBlank(draft)) continue;
    if (readDecimal(draft.quantity) === null) return `Enter a number for the quantity on line ${index + 1}.`;
    if (readPriceCents(draft.unit) === null) return `Enter a number for the price on line ${index + 1}.`;
  }
  return null;
}

/** The lines to store: blank lines dropped. Check them with lineItemsProblem first. */
export function itemsToSave(drafts: ItemDraft[]): InvoiceLineItem[] {
  return drafts.filter((draft) => !isBlank(draft)).map(draftToItem);
}

// What the invoice form saves. InvoiceFields is the form state without the lines.
export type InvoiceDraft = {
  number: string;
  clientId: string;
  projectId: string;
  status: InvoiceStatus;
  issuedAt: string;
  dueAt: string;
  notes: string;
  lineItems: InvoiceLineItem[];
};

export type InvoiceFields = Omit<InvoiceDraft, "lineItems">;

export function invoiceFieldsFrom(invoice: InvoiceRow | null, clients: ClientRow[], nextNumber: string): InvoiceFields {
  const status = invoice?.status;
  return {
    number: invoice?.number ?? nextNumber,
    clientId: invoice?.clientId ?? clients[0]?.id ?? "",
    projectId: invoice?.projectId ?? "",
    status: status === "sent" || status === "paid" || status === "overdue" ? status : "draft",
    issuedAt: invoice?.issuedAt ?? "",
    dueAt: invoice?.dueAt ?? "",
    notes: invoice?.notes ?? "",
  };
}

/**
 * The fields of `draft` that differ from `initial`, the values a form opened
 * with. An edit form sends only these, so it does not overwrite a field that
 * another tab changed while the form was open.
 */
export function changedFields<T extends object>(initial: T, draft: T): Partial<T> {
  const changes: Partial<T> = {};
  for (const key of Object.keys(draft) as (keyof T)[]) {
    if (JSON.stringify(draft[key]) !== JSON.stringify(initial[key])) changes[key] = draft[key];
  }
  return changes;
}
