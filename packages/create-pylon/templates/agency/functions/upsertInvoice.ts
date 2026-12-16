import { mutation, v } from "@pylonsync/functions";
import { withoutNulls } from "../lib/args";
import { emailMatchesOwner } from "../lib/owner";
import { INVOICE_NUMBER_MAX, lineItemsTotal, type ClientRow, type InvoiceLineItem, type ProjectRow } from "../lib/agency";

// upsertInvoice — owner-only. Create a bill or edit one (pass `id`). An edit
// changes only the fields it sends. An empty projectId removes the project. The client
// is referenced by id and must exist; we denormalize its name onto the invoice
// (`clientName`) so the list renders without a join, and so the bill keeps the
// name it was issued under even if the contact is renamed later. An optional
// project link works the same way (`projectTitle`).
//
// `lineItems` is the source of truth for the amount: when present we store it
// (JSON) and compute `amountCents = Σ quantity × unitCents` server-side, so the
// total can never disagree with the breakdown the client sent. When omitted we
// fall back to the explicit `amountCents` (a one-line bill), and an edit that
// sends only `amountCents` removes the stored lines, so the preview and the PDF
// show the new amount. Amounts are cents.
type Args = {
  id?: string;
  number?: string;
  clientId?: string;
  projectId?: string;
  lineItems?: InvoiceLineItem[];
  amountCents?: number;
  status?: string;
  issuedAt?: string;
  dueAt?: string;
  notes?: string;
};

const STATUSES = new Set(["draft", "sent", "paid", "overdue"]);
const clip = (s: string | undefined, max: number): string | null =>
  s != null && s.trim().length > 0 ? s.trim().slice(0, max) : null;

export default mutation<Args, { ok: boolean; id: string }>({
  auth: "user",
  args: {
    id: v.optional(v.string()),
    number: v.optional(v.string()),
    clientId: v.optional(v.string()),
    projectId: v.optional(v.string()),
    lineItems: v.optional(
      v.array(
        v.object({ description: v.string(), quantity: v.number(), unitCents: v.int() }),
      ),
    ),
    amountCents: v.optional(v.int()),
    status: v.optional(v.string()),
    issuedAt: v.optional(v.string()),
    dueAt: v.optional(v.string()),
    notes: v.optional(v.string()),
  },
  async handler(ctx, sent) {
    const args = withoutNulls(sent);
    const me = await ctx.db.get("User", ctx.auth.userId);
    if (!emailMatchesOwner(me?.email as string | undefined, ctx.env.PYLON_OWNER_EMAIL)) {
      throw ctx.error("POLICY_DENIED", "Only the owner can manage invoices.");
    }
    const number = args.number?.trim();
    if ((number === undefined && !args.id) || (number !== undefined && (number.length < 1 || number.length > INVOICE_NUMBER_MAX))) {
      throw ctx.error("INVALID_ARGS", "An invoice number is required.");
    }
    if (!args.id && !args.clientId) throw ctx.error("INVALID_ARGS", "Pick a client for this invoice.");
    if (args.status !== undefined && !STATUSES.has(args.status.trim())) {
      throw ctx.error("INVALID_ARGS", "Status must be draft, sent, paid, or overdue.");
    }

    // Only the fields the caller sent. A new invoice gets defaults for the rest.
    const patch: Record<string, unknown> = {};
    if (number !== undefined) patch.number = number;

    if (args.clientId !== undefined) {
      // deleteClient takes the same lock, so the client cannot go away before
      // the invoice is written.
      await ctx.db.advisoryLock(`client:${args.clientId}`);
      // The owner check above is the gate. The policy denies client reads.
      const client = (await ctx.db.unsafe.get("Client", args.clientId)) as ClientRow | null;
      if (!client) throw ctx.error("INVALID_ARGS", "Pick a client for this invoice.");
      patch.clientId = client.id;
      patch.clientName = client.name;
    }

    if (args.projectId !== undefined) {
      const project = args.projectId
        ? ((await ctx.db.get("Project", args.projectId)) as ProjectRow | null)
        : null;
      patch.projectId = project?.id ?? null;
      patch.projectTitle = project?.title ?? null;
    }

    if (args.lineItems !== undefined) {
      // Normalize line items; when present they define the total.
      const items: InvoiceLineItem[] = args.lineItems
        .map((it) => ({
          description: (it.description ?? "").trim().slice(0, 300),
          quantity: Math.max(0, Number(it.quantity) || 0),
          unitCents: Math.max(0, Math.trunc(Number(it.unitCents) || 0)),
        }))
        .filter((it) => it.description.length > 0 || it.unitCents > 0);
      patch.lineItems = items.length > 0 ? JSON.stringify(items) : null;
      patch.amountCents =
        items.length > 0 ? lineItemsTotal(items) : Math.max(0, Math.trunc(args.amountCents ?? 0));
    } else if (args.amountCents !== undefined) {
      patch.amountCents = Math.max(0, Math.trunc(args.amountCents));
      patch.lineItems = null;
    }

    if (args.status !== undefined) patch.status = args.status.trim();
    if (args.issuedAt !== undefined) patch.issuedAt = clip(args.issuedAt, 20);
    if (args.dueAt !== undefined) patch.dueAt = clip(args.dueAt, 20);
    if (args.notes !== undefined) patch.notes = clip(args.notes, 2000);

    if (args.id) {
      // The owner check above is the gate. The policy denies client reads.
      const existing = await ctx.db.unsafe.get("Invoice", args.id);
      if (!existing) throw ctx.error("NOT_FOUND", "Invoice not found.");
      if (Object.keys(patch).length > 0) await ctx.db.unsafe.update("Invoice", args.id, patch);
      return { ok: true, id: args.id };
    }

    const id = await ctx.db.unsafe.insert("Invoice", {
      amountCents: 0,
      status: "draft",
      ...patch,
      createdAt: new Date().toISOString(),
    });
    return { ok: true, id };
  },
});
