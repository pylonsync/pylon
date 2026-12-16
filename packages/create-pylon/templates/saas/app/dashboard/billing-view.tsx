"use client";

import { useEffect, useState } from "react";
import { callFn } from "@pylonsync/react";
import type { BillingInterval } from "@/components/billing/interval-toggle";
import { PlanCard, type BillingAction } from "@/components/billing/plan-card";
import { billingErrorText } from "@/lib/errors";
import { isActiveSubscription, isManager, type Subscription } from "@/lib/workspace";

/**
 * Billing with the Stripe actions from @pylonsync/stripe (callFn → /api/fn/*).
 * Upgrade opens Stripe Checkout; Manage opens the Customer Portal; the
 * webhook keeps the StripeSubscription row in sync, so the page shows the new
 * plan after the return from Stripe. Until STRIPE_SECRET_KEY and
 * STRIPE_PRICE_PRO are set, the actions fail and the page says billing is not
 * available.
 */
export function BillingView({
  tenantId,
  role,
  subscription,
}: {
  tenantId: string;
  role: string;
  subscription: Subscription | null;
}) {
  const canManage = isManager(role);
  const active = isActiveSubscription(subscription);
  const [interval, setBillingInterval] = useState<BillingInterval>("annual");
  const [busy, setBusy] = useState<BillingAction | null>(null);
  const [error, setError] = useState<string | null>(null);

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

  const here = () => `${window.location.origin}/dashboard/billing`;

  function checkout(chosen: BillingInterval) {
    return run("upgrade", async () => {
      const res = await callFn<{ url: string }>("createCheckoutSession", {
        plan: "pro",
        referenceId: tenantId,
        annual: chosen === "annual",
        successUrl: here(),
        cancelUrl: here(),
      });
      window.location.assign(res.url);
    });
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

  return (
    <div className="mx-auto max-w-2xl space-y-4">
      <PlanCard
        subscription={subscription}
        canManage={canManage}
        interval={interval}
        busy={busy}
        error={error}
        onIntervalChange={setBillingInterval}
        onUpgrade={() => void checkout(interval)}
        onManage={() =>
          void run("manage", async () => {
            const res = await callFn<{ url: string }>("createBillingPortalSession", {
              referenceId: tenantId,
              returnUrl: here(),
            });
            window.location.assign(res.url);
          })
        }
        onCancel={async () => {
          // The cancel dialog shows a failure and stays open, so this call
          // rejects instead of going through run().
          await callFn("cancelSubscription", { referenceId: tenantId, scheduleAtPeriodEnd: true });
          window.location.reload();
        }}
        onRestore={() =>
          void run("restore", async () => {
            await callFn("restoreSubscription", { referenceId: tenantId });
            window.location.reload();
          })
        }
      />
      {/* Setup for you, not shown to customers: set STRIPE_SECRET_KEY,
          STRIPE_WEBHOOK_SECRET, and STRIPE_PRICE_PRO, and point the Stripe
          webhook at /api/fn/stripeWebhook. See lib/billing.ts. */}
      <p className="text-xs text-muted-foreground">Stripe processes payments and invoices.</p>
    </div>
  );
}
