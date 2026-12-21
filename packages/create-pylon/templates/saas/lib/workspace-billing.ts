import type { ActionCtx, MutationCtx, QueryCtx } from "@pylonsync/functions";
import { stripeRequest } from "@pylonsync/stripe";
import { ACTIVE_STATUSES } from "./plans";
import { BATCH } from "./project-lock";

/** One Stripe API call. Tests pass a fake. */
export type StripeCall = <T>(
  method: "GET" | "POST" | "DELETE",
  path: string,
  body?: Record<string, unknown>,
  opts?: { idempotencyKey?: string },
) => Promise<T>;

export interface StripeSub {
  id: string;
  status: string;
  cancel_at_period_end?: boolean;
  /** Unix seconds. */
  created?: number;
}

interface Page<T> {
  data: T[];
  has_more: boolean;
}

/** Stripe statuses after which a subscription never charges again. */
const ENDED = ["canceled", "incomplete_expired"];

/** The longest one Stripe call may take. */
export const STRIPE_CALL_TIMEOUT_MS = 10_000;

/**
 * A Stripe call with the app's secret key. Each call is aborted after
 * STRIPE_CALL_TIMEOUT_MS. With `deadline` (Unix ms), a call also ends at the
 * deadline, and a call after it fails at once, so an action stops before the
 * runtime's function timeout.
 */
export function stripeCaller(secretKey: string, opts: { deadline?: number } = {}): StripeCall {
  return (method, path, body, callOpts) => {
    const left = opts.deadline === undefined ? STRIPE_CALL_TIMEOUT_MS : opts.deadline - Date.now();
    if (left <= 0) return Promise.reject(new Error("The time for Stripe calls in this run is used up."));
    return stripeRequest(
      { secretKey, timeoutMs: Math.min(STRIPE_CALL_TIMEOUT_MS, left), idempotencyKey: callOpts?.idempotencyKey },
      method,
      path,
      body,
    );
  };
}

async function listAll<T extends { id: string }>(call: StripeCall, path: string): Promise<T[]> {
  const all: T[] = [];
  for (let after: string | null = null; ; ) {
    const page: Page<T> = await call<Page<T>>(
      "GET",
      `${path}${path.includes("?") ? "&" : "?"}limit=100${after ? `&starting_after=${encodeURIComponent(after)}` : ""}`,
    );
    all.push(...page.data);
    if (!page.has_more || page.data.length === 0) return all;
    after = page.data[page.data.length - 1].id;
  }
}

/** Every subscription of the customer, in every status, from Stripe. */
export function listSubscriptions(call: StripeCall, customerId: string): Promise<StripeSub[]> {
  return listAll<StripeSub>(call, `/subscriptions?customer=${encodeURIComponent(customerId)}&status=all`);
}

/** True when the subscription charges again at the end of its period. */
export function renews(sub: StripeSub): boolean {
  return ACTIVE_STATUSES.includes(sub.status) && !sub.cancel_at_period_end;
}

/** Expires the customer's open Checkout pages, so no new subscription starts from one. */
export async function expireOpenCheckouts(call: StripeCall, customerId: string): Promise<void> {
  const sessions = await listAll<{ id: string }>(
    call,
    `/checkout/sessions?customer=${encodeURIComponent(customerId)}&status=open`,
  );
  for (const session of sessions) {
    await call("POST", `/checkout/sessions/${encodeURIComponent(session.id)}/expire`);
  }
}

/** Cancels now each subscription that has not ended. A canceled subscription cannot be restored. */
export async function endSubscriptions(call: StripeCall, subs: StripeSub[]): Promise<number> {
  let ended = 0;
  for (const sub of subs) {
    if (ENDED.includes(sub.status)) continue;
    await call("DELETE", `/subscriptions/${encodeURIComponent(sub.id)}`);
    ended++;
  }
  return ended;
}

/** A payment intent as an invoice holds it: its id, or the object with `expand`. */
type InvoicePayment = string | { id: string; status?: string } | null | undefined;

interface Invoice {
  id: string;
  status: string;
  amount_paid?: number;
  payment_intent?: InvoicePayment;
  currency?: string;
  /** The customer balance before finalization. Negative is a credit. */
  starting_balance?: number;
  /** The customer balance after finalization. Null before finalization. */
  ending_balance?: number | null;
}

interface BalanceTransaction {
  id: string;
  metadata?: Record<string, string>;
}

interface Refund {
  id: string;
  status: string;
  amount?: number;
}

/** Refund statuses that can still change to succeeded or failed. */
const REFUND_UNSETTLED = ["pending", "requires_action"];
/** Refund statuses after which Stripe does not refund. */
const REFUND_FAILED = ["failed", "canceled"];

/**
 * Refunds the payment of one paid invoice. Returns "done" when Stripe
 * refunded all of it, and "waiting" while a refund is pending or needs
 * action. A refund that failed or was canceled is made again with a new
 * idempotency key; the call then throws, so the job tries again later.
 */
async function refundInvoice(call: StripeCall, invoice: Invoice, paymentIntent: string): Promise<"done" | "waiting"> {
  const refunds = await listAll<Refund>(call, `/refunds?payment_intent=${encodeURIComponent(paymentIntent)}`);
  if (refunds.some((r) => REFUND_UNSETTLED.includes(r.status))) return "waiting";
  const refunded = refunds.filter((r) => r.status === "succeeded").reduce((sum, r) => sum + (r.amount ?? 0), 0);
  if (refunded >= (invoice.amount_paid ?? 0)) return "done";
  const failed = refunds.filter((r) => REFUND_FAILED.includes(r.status)).length;
  let refund: Refund;
  try {
    refund = await call<Refund>(
      "POST",
      "/refunds",
      { payment_intent: paymentIntent, metadata: { reason: "workspace_deleted", invoice: invoice.id } },
      // A new key after each failed refund, so Stripe makes a new refund
      // instead of returning the failed one.
      { idempotencyKey: `workspace-cleanup-refund-${invoice.id}-${failed}` },
    );
  } catch (err) {
    if ((err as { code?: string }).code === "charge_already_refunded") return "done";
    throw err;
  }
  if (refund.status === "succeeded") return "done";
  if (REFUND_UNSETTLED.includes(refund.status)) return "waiting";
  throw new Error(`Stripe did not refund invoice ${invoice.id}: the refund ${refund.id} is ${refund.status}.`);
}

function errorText(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

/** A part of a paid invoice that the cleanup job finishes: the payment refund, or the credit restore. */
export type InvoiceSettlement = "refund" | "credit";

/**
 * The invoice refunds and credit restores that the cleanup job finished,
 * saved on WorkspaceCleanup.settledInvoices as "refund:<invoice id>" and
 * "credit:<invoice id>". A later run does not read Stripe again for them.
 * A refund key counts only in the round that saved it (roundSettlements):
 * Stripe can change a succeeded refund to failed later, so each round reads
 * the refunds again. A credit restore cannot be undone, so its key stays
 * until the job ends.
 */
export interface SettledInvoices {
  has(part: InvoiceSettlement, invoiceId: string): boolean;
  /** Saves that the part of the invoice is finished. */
  record(part: InvoiceSettlement, invoiceId: string): Promise<void>;
}

/** The key of a finished part in WorkspaceCleanup.settledInvoices. */
export function settlementKey(part: InvoiceSettlement, invoiceId: string): string {
  return `${part}:${invoiceId}`;
}

/** The keys of `settled` that stay when a round ends or starts again: the credit restores. */
export function roundSettlements(settled: string[]): string[] {
  return settled.filter((key) => !key.startsWith("refund:"));
}

/** Nothing saved, and saving does nothing. */
const NO_SETTLED_INVOICES: SettledInvoices = { has: () => false, record: async () => {} };

/**
 * Gives back the customer credit that a paid invoice used. Stripe applies
 * the customer's credit balance when it finalizes an invoice, and can mark
 * the invoice paid with no payment. Each restore is a balance transaction
 * with the invoice id in its metadata, so a later check finds it and does
 * not restore the credit twice. When the credit is given back, it is saved
 * in `settled`, so a later run does not read the balance again.
 */
async function restoreInvoiceCredit(
  call: StripeCall,
  customerId: string,
  invoice: Invoice,
  settled: SettledInvoices,
): Promise<void> {
  if (typeof invoice.starting_balance !== "number" || typeof invoice.ending_balance !== "number") return;
  const used = invoice.ending_balance - invoice.starting_balance;
  if (used <= 0 || settled.has("credit", invoice.id)) return;
  const path = `/customers/${encodeURIComponent(customerId)}/balance_transactions`;
  const restored = await listAll<BalanceTransaction>(call, path);
  if (restored.some((t) => t.metadata?.reason === "workspace_deleted" && t.metadata?.invoice === invoice.id)) {
    await settled.record("credit", invoice.id);
    return;
  }
  await call(
    "POST",
    path,
    {
      // A negative amount is a credit.
      amount: -used,
      currency: invoice.currency,
      description: `Credit given back for invoice ${invoice.id} of a deleted workspace`,
      metadata: { reason: "workspace_deleted", invoice: invoice.id },
    },
    { idempotencyKey: `workspace-cleanup-credit-${invoice.id}` },
  );
  await settled.record("credit", invoice.id);
}

/**
 * Makes sure nobody pays for the subscriptions that Stripe created at or
 * after `sinceMs` (Unix ms). Those started from a Checkout page that was
 * still open when the workspace was deleted. For each invoice of those
 * subscriptions:
 *
 * - draft: finalized with automatic collection off, then handled as the
 *   invoice Stripe returns (open: voided; paid: refunded). Stripe deletes
 *   only one-off drafts; a subscription's draft must be finalized and voided.
 * - open or uncollectible: voided, so Stripe does not collect it. Stripe
 *   gives back the customer credit applied to a voided invoice. While a
 *   payment is processing (for example a bank debit), the invoice cannot be
 *   voided; it is "waiting" until the payment ends.
 * - paid: the payment is refunded (refundInvoice), then the customer credit
 *   that the invoice used is given back (restoreInvoiceCredit). Each part is
 *   saved in `settled` when it is finished, so a later run skips its Stripe
 *   reads and has its time for the other part. A refund that fails does not
 *   stop the credit restore; its error is thrown after the restore, so the
 *   job tries the refund again.
 *
 * Returns the invoices that are waiting for a payment or a refund to end.
 * The cleanup job checks them again until none is left.
 */
export async function settleNewSubscriptionPayments(
  call: StripeCall,
  customerId: string,
  subs: StripeSub[],
  sinceMs: number,
  settled: SettledInvoices = NO_SETTLED_INVOICES,
): Promise<string[]> {
  const waiting: string[] = [];
  for (const sub of subs) {
    // Stripe's `created` is in whole seconds.
    if (sub.created === undefined || sub.created < Math.floor(sinceMs / 1000)) continue;
    const invoices = await listAll<Invoice>(
      call,
      `/invoices?subscription=${encodeURIComponent(sub.id)}&expand%5B%5D=data.payment_intent`,
    );
    for (const listed of invoices) {
      let invoice = listed;
      if (invoice.status === "draft") {
        invoice = await call<Invoice>(
          "POST",
          `/invoices/${encodeURIComponent(invoice.id)}/finalize`,
          { auto_advance: false, expand: ["payment_intent"] },
        );
      }
      const payment = invoice.payment_intent;
      const paymentId = typeof payment === "string" ? payment : payment?.id;
      const paymentStatus = typeof payment === "object" ? payment?.status : undefined;
      if (invoice.status === "draft") {
        throw new Error(`Stripe did not finalize the draft invoice ${invoice.id}.`);
      } else if (invoice.status === "open" || invoice.status === "uncollectible") {
        if (paymentStatus === "processing") {
          waiting.push(`invoice ${invoice.id}: a payment is processing`);
        } else {
          await call("POST", `/invoices/${encodeURIComponent(invoice.id)}/void`);
        }
      } else if (invoice.status === "paid") {
        let refundError: unknown = null;
        if (paymentId && invoice.amount_paid && !settled.has("refund", invoice.id)) {
          try {
            if ((await refundInvoice(call, invoice, paymentId)) === "waiting") {
              waiting.push(`invoice ${invoice.id}: the refund is not complete`);
            } else {
              await settled.record("refund", invoice.id);
            }
          } catch (err) {
            refundError = err;
          }
        }
        try {
          await restoreInvoiceCredit(call, customerId, invoice, settled);
        } catch (err) {
          if (refundError === null) throw err;
          throw new Error(
            `The refund of invoice ${invoice.id} failed (${errorText(refundError)}), and its credit restore failed (${errorText(err)}).`,
          );
        }
        if (refundError) throw refundError;
      }
    }
  }
  return waiting;
}

/** The steps of the cleanup job for one customer, in order. */
export const CLEANUP_STEPS = ["expire", "cancel", "refund"] as const;
export type CleanupStepName = (typeof CLEANUP_STEPS)[number];

/**
 * One cleanup step for one customer of a deleted workspace:
 *
 * - expire: expires the customer's open Checkout pages.
 * - cancel: cancels the customer's subscriptions that have not ended.
 * - refund: settleNewSubscriptionPayments for the subscriptions created at
 *   or after `refundSinceMs`.
 *
 * Returns the reasons to check again (only refund has them). Throws when a
 * Stripe call fails.
 */
export async function runCleanupStep(
  call: StripeCall,
  customerId: string,
  step: CleanupStepName,
  refundSinceMs: number,
  settled: SettledInvoices = NO_SETTLED_INVOICES,
): Promise<string[]> {
  if (step === "expire") {
    await expireOpenCheckouts(call, customerId);
    return [];
  }
  const subs = await listSubscriptions(call, customerId);
  if (step === "cancel") {
    await endSubscriptions(call, subs);
    return [];
  }
  return settleNewSubscriptionPayments(call, customerId, subs, refundSinceMs, settled);
}

/**
 * Lock the Stripe customers of a workspace for the rest of the transaction.
 * _pylonStripeSetCustomerId and _deleteWorkspaceData take it, so a customer
 * that a first Checkout creates is recorded before the delete, or the
 * Checkout fails.
 */
export async function lockBilling(ctx: Pick<MutationCtx, "db">, orgId: string): Promise<void> {
  await ctx.db.advisoryLock(`org-billing:${orgId}`);
}

type Reader = Pick<QueryCtx, "db">;

/** Every row of `entity` that matches `filter`, read in pages by id. */
async function readAll(ctx: Reader, entity: string, filter: Record<string, unknown>) {
  const rows: Array<Record<string, unknown>> = [];
  for (let after = ""; ; ) {
    // The server can return fewer rows than $limit, so only an empty page ends the loop.
    const page = await ctx.db.unsafe.query(entity, {
      ...filter,
      ...(after ? { id: { $gt: after } } : {}),
      $order: { id: "asc" },
      $limit: BATCH,
    });
    if (page.length === 0) return rows;
    rows.push(...page);
    after = String(page[page.length - 1].id);
  }
}

/** The customers recorded in OrgStripeCustomer for the workspace. They stay after the delete. */
export async function recordedCustomerIds(ctx: Reader, orgId: string): Promise<string[]> {
  const rows = await readAll(ctx, "OrgStripeCustomer", { orgId });
  return [...new Set(rows.map((row) => String(row.customerId)))].sort();
}

/**
 * Every Stripe customer of the workspace: the one on the Org row, each one
 * recorded in OrgStripeCustomer, and each one on a subscription row. Two
 * first Checkouts at the same time can create two customers, and the Org row
 * keeps only the last one.
 */
export async function workspaceCustomerIds(ctx: Reader, orgId: string): Promise<string[]> {
  const ids = new Set<string>();
  const org = (await ctx.db.unsafe.get("Org", orgId)) as { stripeCustomerId?: string | null } | null;
  if (org?.stripeCustomerId) ids.add(org.stripeCustomerId);
  for (const id of await recordedCustomerIds(ctx, orgId)) ids.add(id);
  for (const row of await readAll(ctx, "StripeSubscription", { referenceId: orgId })) {
    if (row.stripeCustomerId) ids.add(String(row.stripeCustomerId));
  }
  return [...ids].sort();
}

/** The cleanup job checks Stripe for this long after a workspace is deleted. */
export const CLEANUP_WINDOW_MS = 60 * 60 * 1000;
/** Time between two checks in the cleanup window. */
export const CLEANUP_EVERY_MS = 5 * 60 * 1000;
/** Time between two checks after the window, while a payment or refund has not ended. */
export const CLEANUP_WAITING_EVERY_MS = 60 * 60 * 1000;
/** The longest wait before the job tries again after a failed check. */
const CLEANUP_MAX_BACKOFF_MS = 60 * 60 * 1000;

/**
 * What the cleanup job does after one round, that is one check of each
 * step of each customer of a deleted workspace.
 *
 * A Checkout request that started before the delete can create a Checkout
 * page after it. So the job checks again every CLEANUP_EVERY_MS until
 * CLEANUP_WINDOW_MS after the delete. After the window, the job ends after
 * the first round that started at or after the end of the window
 * (`roundStartedAt`, Unix ms) and succeeds with each payment and refund
 * settled (`settled`). A round that started in the window and ends after
 * it is followed at once by a new round. While a payment or refund is not
 * settled, the job checks again every CLEANUP_WAITING_EVERY_MS. A failed
 * round is tried again with a longer wait each time, without a limit.
 */
export function nextCleanupStep(
  job: { deletedAt: string; attempts: number },
  outcome: { ok: true; settled: boolean; roundStartedAt: number } | { ok: false },
  now: number,
): { done: true } | { done: false; attempts: number; nextAttemptAt: string } {
  const windowEnd = Date.parse(job.deletedAt) + CLEANUP_WINDOW_MS;
  if (outcome.ok) {
    if (now < windowEnd) {
      return {
        done: false,
        attempts: 0,
        nextAttemptAt: new Date(Math.min(now + CLEANUP_EVERY_MS, windowEnd)).toISOString(),
      };
    }
    // A Checkout page can appear in the window after this round's expire step.
    if (!(outcome.roundStartedAt >= windowEnd)) {
      return { done: false, attempts: 0, nextAttemptAt: new Date(now).toISOString() };
    }
    if (outcome.settled) return { done: true };
    return { done: false, attempts: 0, nextAttemptAt: new Date(now + CLEANUP_WAITING_EVERY_MS).toISOString() };
  }
  const attempts = job.attempts + 1;
  const wait = Math.min(60_000 * 2 ** (attempts - 1), CLEANUP_MAX_BACKOFF_MS);
  return { done: false, attempts, nextAttemptAt: new Date(now + wait).toISOString() };
}

/**
 * The steps that ended in the current round of a cleanup job, by
 * `customerId:step`: "done", or "waiting" when a payment or refund has not
 * settled. Saved on WorkspaceCleanup.progress after each step.
 */
export type CleanupProgress = Record<string, "done" | "waiting">;

/**
 * What _recordWorkspaceCleanupStep saves: a state for a step, "clear" to
 * remove the state of a step, or "reset" to remove every state of the round.
 */
export type CleanupStepState = "done" | "waiting" | "clear" | "reset";

/** Reads WorkspaceCleanup.progress. A value of another shape counts as no progress. */
export function parseCleanupProgress(value: unknown): CleanupProgress {
  const progress: CleanupProgress = {};
  if (!value || typeof value !== "object" || Array.isArray(value)) return progress;
  for (const [key, state] of Object.entries(value)) {
    if (state === "done" || state === "waiting") progress[key] = state;
  }
  return progress;
}

/** A WorkspaceCleanup row with the customers to check. */
export interface CleanupJob {
  id: string;
  orgId: string;
  deletedAt: string;
  /** Subscriptions Stripe created at or after this time are refunded. */
  refundSince: string;
  attempts: number;
  customerIds: string[];
  progress: CleanupProgress;
  /** When the first run of the current round started, if a step of it has a state. */
  roundStartedAt?: string;
  /** The invoice refunds and credit restores the job finished (settlementKey). */
  settledInvoices: string[];
}

/** Reads WorkspaceCleanup.settledInvoices. A value of another shape counts as none. */
export function parseSettledInvoices(value: unknown): string[] {
  if (!Array.isArray(value)) return [];
  return value.filter((id): id is string => typeof id === "string");
}

/**
 * Runs one cleanup round, or the part of it that earlier runs did not end.
 *
 * Invariant: the job ends (the round is complete with each step "done")
 * only when, for each customer of the workspace, in one round: no open
 * Checkout page is left, each subscription is canceled, and each invoice of
 * a subscription created at or after `refundSince` is voided or refunded
 * with succeeded refunds.
 *
 * A step's saved state is valid only for the Stripe state it saw. So a
 * customer's steps form a chain (expire, cancel, refund): a step's state is
 * saved only when each earlier step of that customer is "done" in this
 * round, and a saved state counts only when no earlier step ran after it.
 * A step after a failed or unfinished step still runs, so Stripe makes
 * progress, but its state is not saved. A saved state that does not count is
 * cleared, and the step runs again.
 *
 * A Checkout request that started before the delete can create a Checkout
 * page until CLEANUP_WINDOW_MS after the delete. So a state saved by a round
 * that started before the window ended does not count in a run after it:
 * the run starts a new round. Only a round that started after the window can
 * end the job, and in that round no new Checkout page can appear after its
 * expire step.
 *
 * A "waiting" step (a payment or refund that Stripe has not finished) is
 * checked once per round: a run skips it like a done step, so the steps of
 * the other customers run first. The round then ends unsettled, and the next
 * round checks it again. A round that fails does not end, so a run of a
 * failed round checks each skipped "waiting" step again after the other
 * steps. A run after a failed run (`attempts` > 0) checks each "waiting"
 * step in its place, and it starts at customer `attempts` modulo the number
 * of customers. So a customer whose Stripe calls use up the time budget of
 * each run is not first in every run, and a payment that ends is refunded
 * also while another customer's steps keep failing.
 *
 * Each state is saved when its step ends (_recordWorkspaceCleanupStep), so a
 * run that stops at its time budget does not repeat the steps that ended.
 * When each step of the round has a state, the round result is saved
 * (_recordWorkspaceCleanup) with the time the round started, and the next
 * round starts with no progress.
 * Returns false when a step failed; the job then tries again later.
 */
export async function runCleanup(
  ctx: Pick<ActionCtx, "runMutation">,
  call: StripeCall,
  job: Pick<
    CleanupJob,
    "id" | "customerIds" | "refundSince" | "progress" | "deletedAt" | "roundStartedAt" | "attempts"
  > &
    Partial<Pick<CleanupJob, "settledInvoices">>,
): Promise<boolean> {
  let error: string | null = null;
  const runStartedAt = Date.now();
  const refundSinceMs = Date.parse(job.refundSince);
  const progress: CleanupProgress = { ...job.progress };
  const waiting: string[] = [];
  const save = (key: string, state: CleanupStepState) =>
    ctx.runMutation("_recordWorkspaceCleanupStep", {
      id: job.id,
      key,
      state,
      roundStartedAt: new Date(runStartedAt).toISOString(),
    });
  const finished = new Set(job.settledInvoices ?? []);
  const settledInvoices: SettledInvoices = {
    has: (part, invoiceId) => finished.has(settlementKey(part, invoiceId)),
    async record(part, invoiceId) {
      const key = settlementKey(part, invoiceId);
      if (finished.has(key)) return;
      await ctx.runMutation("_recordWorkspaceCleanupInvoice", { id: job.id, key });
      finished.add(key);
    },
  };
  const windowEnd = Date.parse(job.deletedAt) + CLEANUP_WINDOW_MS;
  const savedRoundStartedAt = job.roundStartedAt ? Date.parse(job.roundStartedAt) : Number.NaN;
  if (runStartedAt >= windowEnd && !(savedRoundStartedAt >= windowEnd) && Object.keys(progress).length > 0) {
    // The saved states are from a round that started in the window, or from
    // a version that did not save the round's start. One mutation removes
    // them all, so a run that stops here leaves none of them.
    for (const key of Object.keys(progress)) delete progress[key];
    await save("", "reset");
  }
  // True when a state saved by an earlier run counts in this round.
  let kept = false;
  // Runs a saved "waiting" step again. Only the refund step can wait, and it
  // is the last step of the chain, so no later state depends on it.
  const recheckWaiting = async (customerId: string, key: string) => {
    const step = key.slice(customerId.length + 1) as CleanupStepName;
    try {
      const reasons = await runCleanupStep(call, customerId, step, refundSinceMs, settledInvoices);
      if (reasons.length === 0) {
        progress[key] = "done";
        await save(key, "done");
        return;
      }
      waiting.push(...reasons.map((reason) => `${customerId}: ${reason}`));
      return;
    } catch (err) {
      console.error(`workspace cleanup: the ${step} step of customer ${customerId} failed`, err);
    }
    waiting.push(`${customerId} ${step}: not complete at the last check`);
  };
  // The saved "waiting" steps that this run skipped.
  const skippedWaiting: Array<{ customerId: string; key: string }> = [];
  const afterFailure = job.attempts > 0;
  const first = job.customerIds.length > 0 ? job.attempts % job.customerIds.length : 0;
  const customerIds = [...job.customerIds.slice(first), ...job.customerIds.slice(0, first)];
  for (const customerId of customerIds) {
    // True while each earlier step of this customer is "done" in this round.
    let chain = true;
    // True while each earlier step was skipped as saved. A state saved before
    // an earlier step ran again is older than that step, so it does not count.
    let unchanged = true;
    for (const step of CLEANUP_STEPS) {
      const key = `${customerId}:${step}`;
      const saved = progress[key];
      if (chain && unchanged && saved !== undefined) {
        kept = true;
        if (saved === "waiting") {
          chain = false;
          if (afterFailure) await recheckWaiting(customerId, key);
          else skippedWaiting.push({ customerId, key });
        }
        continue;
      }
      if (saved !== undefined) {
        delete progress[key];
        await save(key, "clear");
      }
      unchanged = false;
      try {
        const reasons = await runCleanupStep(call, customerId, step, refundSinceMs, settledInvoices);
        if (chain) {
          progress[key] = reasons.length > 0 ? "waiting" : "done";
          waiting.push(...reasons.map((reason) => `${customerId}: ${reason}`));
          await save(key, progress[key]);
        }
        if (reasons.length > 0) chain = false;
      } catch (err) {
        chain = false;
        error ??= `${customerId} ${step}: ${err instanceof Error ? err.message : String(err)}`;
        console.error(`workspace cleanup: the ${step} step of customer ${customerId} failed`, err);
      }
    }
  }
  const complete = job.customerIds.every((customerId) =>
    CLEANUP_STEPS.every((step) => progress[`${customerId}:${step}`] !== undefined),
  );
  if (error === null && !complete) error = "A cleanup step did not end.";
  for (const { customerId, key } of skippedWaiting) {
    if (error !== null) await recheckWaiting(customerId, key);
    else waiting.push(`${customerId} ${key.slice(customerId.length + 1)}: not complete at the last check`);
  }
  const settled = !Object.values(progress).includes("waiting");
  // The round started when the first run that saved a state of it started.
  const roundStartedAt =
    kept && savedRoundStartedAt < runStartedAt ? savedRoundStartedAt : runStartedAt;
  await ctx.runMutation(
    "_recordWorkspaceCleanup",
    error === null
      ? {
          id: job.id,
          settled,
          roundStartedAt: new Date(roundStartedAt).toISOString(),
          ...(waiting.length > 0 ? { waiting: waiting.join("; ") } : {}),
        }
      : { id: job.id, error },
  );
  return error === null;
}

type CheckoutArgs = { referenceId?: string } & Record<string, unknown>;
type CheckoutSession = { url: string; id: string };
type CheckoutAction = { handler: (ctx: ActionCtx, args: CheckoutArgs) => Promise<CheckoutSession> };

/**
 * Wraps the billing plugin's Checkout action. After Stripe creates the
 * Checkout page, the wrapper checks that the workspace still exists. If
 * deleteWorkspace deleted it during the request, the wrapper expires the
 * page and the request fails with NOT_FOUND, so nobody pays for a deleted
 * workspace.
 *
 * A request that finds the workspace created its page before the delete
 * committed, and the cleanup job expires that page. If the expire here
 * fails, the cleanup job expires the page too: its customer is in
 * OrgStripeCustomer.
 */
export function expireIfWorkspaceDeleted<T>(pluginAction: T): T {
  const plugin = pluginAction as unknown as CheckoutAction;
  const wrapped: CheckoutAction = {
    ...plugin,
    async handler(ctx, args) {
      const session = await plugin.handler(ctx, args);
      const orgId = args.referenceId ?? ctx.auth.tenantId;
      const org = orgId
        ? await ctx.runQuery("_pylonStripeGetCustomerHolder", { entity: "Org", id: orgId })
        : null;
      if (org) return session;
      try {
        const secretKey = ctx.env.STRIPE_SECRET_KEY;
        if (secretKey) {
          await stripeCaller(secretKey)("POST", `/checkout/sessions/${encodeURIComponent(session.id)}/expire`);
        }
      } catch (err) {
        console.error(`createCheckoutSession: workspace ${orgId} is deleted; expiring Checkout page ${session.id} failed`, err);
      }
      throw ctx.error("NOT_FOUND", "The workspace does not exist.");
    },
  };
  return wrapped as unknown as T;
}
