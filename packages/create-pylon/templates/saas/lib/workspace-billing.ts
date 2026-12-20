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
      `${path}&limit=100${after ? `&starting_after=${encodeURIComponent(after)}` : ""}`,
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

/**
 * Makes sure nobody pays for the subscriptions that Stripe created at or
 * after `sinceMs` (Unix ms). Those started from a Checkout page that was
 * still open when the workspace was deleted. For each invoice of those
 * subscriptions:
 *
 * - draft: deleted, so it is never sent.
 * - open or uncollectible: voided, so Stripe does not collect it. While a
 *   payment is processing (for example a bank debit), the invoice cannot be
 *   voided; it is "waiting" until the payment ends.
 * - paid: refunded (refundInvoice).
 *
 * Returns the invoices that are waiting for a payment or a refund to end.
 * The cleanup job checks them again until none is left.
 */
export async function settleNewSubscriptionPayments(
  call: StripeCall,
  subs: StripeSub[],
  sinceMs: number,
): Promise<string[]> {
  const waiting: string[] = [];
  for (const sub of subs) {
    // Stripe's `created` is in whole seconds.
    if (sub.created === undefined || sub.created < Math.floor(sinceMs / 1000)) continue;
    const invoices = await listAll<Invoice>(
      call,
      `/invoices?subscription=${encodeURIComponent(sub.id)}&expand%5B%5D=data.payment_intent`,
    );
    for (const invoice of invoices) {
      const payment = invoice.payment_intent;
      const paymentId = typeof payment === "string" ? payment : payment?.id;
      const paymentStatus = typeof payment === "object" ? payment?.status : undefined;
      if (invoice.status === "draft") {
        await call("DELETE", `/invoices/${encodeURIComponent(invoice.id)}`);
      } else if (invoice.status === "open" || invoice.status === "uncollectible") {
        if (paymentStatus === "processing") {
          waiting.push(`invoice ${invoice.id}: a payment is processing`);
        } else {
          await call("POST", `/invoices/${encodeURIComponent(invoice.id)}/void`);
        }
      } else if (invoice.status === "paid" && paymentId && invoice.amount_paid) {
        if ((await refundInvoice(call, invoice, paymentId)) === "waiting") {
          waiting.push(`invoice ${invoice.id}: the refund is not complete`);
        }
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
  return settleNewSubscriptionPayments(call, subs, refundSinceMs);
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
 * the first round that succeeds with each payment and refund settled
 * (`settled`); while one is not settled, it checks again every
 * CLEANUP_WAITING_EVERY_MS. A failed round is tried again with a longer wait
 * each time, without a limit.
 */
export function nextCleanupStep(
  job: { deletedAt: string; attempts: number },
  outcome: { ok: true; settled: boolean } | { ok: false },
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
}

/**
 * Runs the steps of the current round that are not done, and saves each
 * step when it ends (_recordWorkspaceCleanupStep). So a run that stops at
 * its time budget does not repeat the steps that ended: the next run starts
 * at the first step that is not done. A step that is "waiting" runs again.
 * A step that fails does not stop the other steps.
 *
 * When each step of the round ended, the round result is saved
 * (_recordWorkspaceCleanup) and the next round starts with no progress.
 * Returns false when a step failed; the job then tries again later.
 */
export async function runCleanup(
  ctx: Pick<ActionCtx, "runMutation">,
  call: StripeCall,
  job: Pick<CleanupJob, "id" | "customerIds" | "refundSince" | "progress">,
): Promise<boolean> {
  let error: string | null = null;
  const refundSinceMs = Date.parse(job.refundSince);
  const progress: CleanupProgress = { ...job.progress };
  const waiting: string[] = [];
  for (const customerId of job.customerIds) {
    for (const step of CLEANUP_STEPS) {
      const key = `${customerId}:${step}`;
      if (progress[key] === "done") continue;
      try {
        const reasons = await runCleanupStep(call, customerId, step, refundSinceMs);
        progress[key] = reasons.length > 0 ? "waiting" : "done";
        waiting.push(...reasons.map((reason) => `${customerId}: ${reason}`));
        await ctx.runMutation("_recordWorkspaceCleanupStep", { id: job.id, key, state: progress[key] });
      } catch (err) {
        error = `${customerId} ${step}: ${err instanceof Error ? err.message : String(err)}`;
        console.error(`workspace cleanup: the ${step} step of customer ${customerId} failed`, err);
      }
    }
  }
  const settled = !Object.values(progress).includes("waiting");
  await ctx.runMutation(
    "_recordWorkspaceCleanup",
    error === null
      ? { id: job.id, settled, ...(waiting.length > 0 ? { waiting: waiting.join("; ") } : {}) }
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
