import { stripeRequest } from "@pylonsync/stripe";
import { ACTIVE_STATUSES } from "./plans";

/** One Stripe API call. Tests pass a fake. */
export type StripeCall = <T>(method: "GET" | "POST" | "DELETE", path: string) => Promise<T>;

export interface StripeSub {
  id: string;
  status: string;
  cancel_at_period_end?: boolean;
}

interface Page<T> {
  data: T[];
  has_more: boolean;
}

/** Stripe statuses after which a subscription never charges again. */
const ENDED = ["canceled", "incomplete_expired"];

/** A Stripe call with the app's secret key. */
export function stripeCaller(secretKey: string): StripeCall {
  return (method, path) => stripeRequest({ secretKey }, method, path);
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
