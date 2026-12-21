"use client";

import { useEffect, useState } from "react";
import { callFn } from "@pylonsync/react";
import type { BillingInterval } from "@/components/billing/interval-toggle";
import { PlanCard, type BillingAction } from "@/components/billing/plan-card";
import { billingErrorText } from "@/lib/errors";
import { planFromSubscription } from "@/lib/plans";
import { isActiveSubscription, isManager, type Subscription } from "@/lib/workspace";

/**
 * Billing with the Stripe actions from @pylonsync/stripe (callFn → /api/fn/*).
 * Upgrade opens Stripe Checkout; Manage opens the Customer Portal; the
 * webhook keeps the StripeSubscription rows in sync, so the page shows the new
 * plan after the return from Stripe. Until STRIPE_SECRET_KEY and
 * STRIPE_PRICE_PRO are set, the actions fail and the page says billing is not
 * available.
 *
 * A workspace can have more than one subscription (two first Checkouts at the
 * same time). The page shows a card for each, with the billing interval and
 * the Stripe subscription id, and each card's actions send that
 * subscription's id.
 */
export function BillingView({
  tenantId,
  role,
  subscriptions,
}: {
  tenantId: string;
  role: string;
  /** From billingSubscriptions: the usable ones, or the latest row, or none. */
  subscriptions: Subscription[];
}) {
  const canManage = isManager(role);
  const active = subscriptions.some((s) => isActiveSubscription(s));
  const [interval, setBillingInterval] = useState<BillingInterval>("annual");
  const [upgrade, setUpgrade] = useState<{ busy: boolean; error: string | null }>({ busy: false, error: null });

  const here = () => `${window.location.origin}/dashboard/billing`;

  async function checkout(chosen: BillingInterval) {
    setUpgrade({ busy: true, error: null });
    try {
      const res = await callFn<{ url: string }>("createCheckoutSession", {
        plan: "pro",
        referenceId: tenantId,
        annual: chosen === "annual",
        successUrl: here(),
        cancelUrl: here(),
      });
      window.location.assign(res.url);
    } catch (err) {
      setUpgrade({ busy: false, error: billingErrorText(err) });
    }
  }

  // `/dashboard/billing?upgrade=pro&interval=annual` (from /pricing or the
  // upgrade dialog) starts checkout with no other click.
  useEffect(() => {
    if (active || !canManage) return;
    const params = new URLSearchParams(window.location.search);
    if (params.get("upgrade") !== "pro") return;
    const chosen: BillingInterval = params.get("interval") === "monthly" ? "monthly" : "annual";
    setBillingInterval(chosen);
    window.history.replaceState(null, "", window.location.pathname);
    void checkout(chosen);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const cards = subscriptions.length > 0 ? subscriptions : [null];
  return (
    <div className="mx-auto max-w-2xl space-y-4">
      {cards.map((subscription) => (
        <SubscriptionCard
          key={subscription?.id ?? "none"}
          tenantId={tenantId}
          subscription={subscription}
          showSubscriptionId={subscriptions.length > 1}
          // The same plan check as the server (planFromSubscriptions): only a
          // renewing subscription with the pro plan keeps the workspace on Pro.
          otherRenews={subscriptions.some(
            (other) => other !== subscription && planFromSubscription(other) === "pro" && !other.cancelAtPeriodEnd,
          )}
          canManage={canManage}
          interval={interval}
          upgrade={upgrade}
          onIntervalChange={setBillingInterval}
          onUpgrade={() => void checkout(interval)}
          returnUrl={here}
        />
      ))}
      {/* Setup for you, not shown to customers: set STRIPE_SECRET_KEY,
          STRIPE_WEBHOOK_SECRET, and STRIPE_PRICE_PRO, and point the Stripe
          webhook at /api/fn/stripeWebhook. See lib/billing.ts. */}
      <p className="text-xs text-muted-foreground">Stripe processes payments and invoices.</p>
    </div>
  );
}

/** One plan card. Manage, cancel and resume act on this card's subscription. */
function SubscriptionCard({
  tenantId,
  subscription,
  showSubscriptionId,
  otherRenews,
  canManage,
  interval,
  upgrade,
  onIntervalChange,
  onUpgrade,
  returnUrl,
}: {
  tenantId: string;
  subscription: Subscription | null;
  showSubscriptionId: boolean;
  otherRenews: boolean;
  canManage: boolean;
  interval: BillingInterval;
  upgrade: { busy: boolean; error: string | null };
  onIntervalChange: (interval: BillingInterval) => void;
  onUpgrade: () => void;
  returnUrl: () => string;
}) {
  const [busy, setBusy] = useState<BillingAction | null>(null);
  const [error, setError] = useState<string | null>(null);
  const target = {
    referenceId: tenantId,
    ...(subscription?.stripeSubscriptionId ? { subscriptionId: subscription.stripeSubscriptionId } : {}),
  };

  async function run(action: BillingAction, fn: () => Promise<void>) {
    setBusy(action);
    setError(null);
    try {
      await fn();
    } catch (err) {
      setError(billingErrorText(err));
      setBusy(null);
    }
  }

  return (
    <PlanCard
      subscription={subscription}
      showSubscriptionId={showSubscriptionId}
      otherRenews={otherRenews}
      canManage={canManage}
      interval={interval}
      busy={upgrade.busy ? "upgrade" : busy}
      error={upgrade.error ?? error}
      onIntervalChange={onIntervalChange}
      onUpgrade={onUpgrade}
      onManage={() =>
        void run("manage", async () => {
          const res = await callFn<{ url: string }>("createBillingPortalSession", {
            ...target,
            returnUrl: returnUrl(),
          });
          window.location.assign(res.url);
        })
      }
      onCancel={async () => {
        // The cancel dialog shows a failure and stays open, so this call
        // rejects instead of going through run().
        await callFn("cancelSubscription", { ...target, scheduleAtPeriodEnd: true });
        window.location.reload();
      }}
      onRestore={() =>
        void run("restore", async () => {
          await callFn("restoreSubscription", target);
          window.location.reload();
        })
      }
    />
  );
}
