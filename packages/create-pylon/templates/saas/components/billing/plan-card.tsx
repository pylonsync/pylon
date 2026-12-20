"use client";

import { useState } from "react";
import { AlertCircle } from "lucide-react";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardFooter, CardHeader, CardTitle } from "@/components/ui/card";
import { ConfirmDialog } from "@/components/confirm-dialog";
import { billingErrorText } from "@/lib/errors";
import { formatDate } from "@/lib/format";
import { FREE_PROJECT_LIMIT, TRIAL_DAYS, annualSavingsPercent, formatPrice, planById } from "@/lib/plans";
import { isActiveSubscription, subscriptionStatusLabel, type Subscription } from "@/lib/workspace";
import { IntervalToggle, type BillingInterval } from "./interval-toggle";

export type BillingAction = "upgrade" | "manage" | "restore";

/**
 * The workspace's plan and the Stripe actions: upgrade with a trial, open
 * the Stripe portal, cancel at the end of the period, or resume. It renders
 * from props; `app/dashboard/billing-view.tsx` calls Stripe.
 */
export function PlanCard({
  subscription,
  showSubscriptionId = false,
  otherRenews = false,
  canManage,
  interval,
  busy,
  error,
  onIntervalChange,
  onUpgrade,
  onManage,
  onCancel,
  onRestore,
}: {
  subscription: Subscription | null;
  /** Show the Stripe subscription id. Set when the page shows more than one subscription. */
  showSubscriptionId?: boolean;
  /** Another subscription of the workspace renews, so a cancel here keeps the workspace on Pro. */
  otherRenews?: boolean;
  canManage: boolean;
  interval: BillingInterval;
  /** The action in progress, if any. */
  busy: BillingAction | null;
  error: string | null;
  onIntervalChange: (interval: BillingInterval) => void;
  onUpgrade: () => void;
  onManage: () => void;
  /** Resolves when the cancel is done. Rejects when Stripe refuses it. */
  onCancel: () => Promise<void>;
  onRestore: () => void;
}) {
  const [confirmCancel, setConfirmCancel] = useState(false);
  // Shown in the cancel dialog, which stays open so the person can try again.
  const [cancelError, setCancelError] = useState<string | null>(null);
  const active = isActiveSubscription(subscription) ? subscription : null;
  const pro = planById("pro")!;
  const price = interval === "annual" ? (pro.annualPerMonth ?? pro.monthly) : pro.monthly;

  return (
    <Card>
      <CardHeader>
        <CardDescription>Plan</CardDescription>
        <CardTitle className="flex items-center gap-2 text-2xl font-semibold capitalize">
          {active ? active.plan : "Free"}
          {active ? <Badge variant="outline">{subscriptionStatusLabel(active.status)}</Badge> : null}
        </CardTitle>
      </CardHeader>
      <CardContent className="space-y-1 text-sm text-muted-foreground">
        {active ? (
          <>
            {typeof active.annual === "boolean" ? <p>Billed {active.annual ? "yearly" : "monthly"}.</p> : null}
            {active.currentPeriodEnd ? (
              <p>
                {active.cancelAtPeriodEnd ? "Ends on" : "Renews on"} {formatDate(active.currentPeriodEnd)}.
              </p>
            ) : null}
            {showSubscriptionId && active.stripeSubscriptionId ? (
              <p>
                Stripe subscription ID: <span className="font-mono text-xs">{active.stripeSubscriptionId}</span>
              </p>
            ) : null}
            {active.status === "trialing" && active.currentPeriodEnd && !active.cancelAtPeriodEnd ? (
              <p>The trial ends and the first charge is on {formatDate(active.currentPeriodEnd)}, unless you cancel.</p>
            ) : null}
          </>
        ) : (
          <p>
            The free plan allows {FREE_PROJECT_LIMIT} active projects. Pro has no project limit and starts with a{" "}
            {TRIAL_DAYS}-day free trial.
          </p>
        )}
        {!canManage ? <p>Only owners and admins can change the plan.</p> : null}
      </CardContent>

      {canManage && !active ? (
        <CardContent className="flex flex-wrap items-center gap-3">
          <IntervalToggle
            value={interval}
            onChange={onIntervalChange}
            savingsPercent={annualSavingsPercent(pro)}
          />
          <span className="text-sm text-muted-foreground">
            Pro is {formatPrice(price)} a month{interval === "annual" ? ", billed yearly" : ""}.
          </span>
        </CardContent>
      ) : null}

      {error ? (
        <CardContent>
          <Alert variant="destructive">
            <AlertCircle />
            <AlertTitle>The billing action did not finish</AlertTitle>
            <AlertDescription>{error}</AlertDescription>
          </Alert>
        </CardContent>
      ) : null}

      {canManage ? (
        <CardFooter className="flex flex-wrap items-center justify-between gap-3 border-t">
          {active ? (
            <>
              <Button variant="outline" onClick={onManage} disabled={busy !== null}>
                {busy === "manage" ? "Opening…" : "Manage billing"}
              </Button>
              {active.cancelAtPeriodEnd ? (
                <Button variant="ghost" onClick={onRestore} disabled={busy !== null}>
                  {busy === "restore" ? "Resuming…" : "Resume subscription"}
                </Button>
              ) : (
                <Button variant="ghost" onClick={() => setConfirmCancel(true)} disabled={busy !== null}>
                  Cancel subscription
                </Button>
              )}
            </>
          ) : (
            <>
              <span className="text-xs text-muted-foreground">
                Stripe asks for a card. It charges nothing for {TRIAL_DAYS} days.
              </span>
              <Button onClick={onUpgrade} disabled={busy !== null}>
                {busy === "upgrade" ? "Opening…" : "Upgrade to Pro"}
              </Button>
            </>
          )}
        </CardFooter>
      ) : null}

      <ConfirmDialog
        open={confirmCancel}
        onOpenChange={(next) => {
          setConfirmCancel(next);
          if (!next) setCancelError(null);
        }}
        title="Cancel the subscription?"
        description={cancelDescription(active, otherRenews)}
        confirmLabel="Cancel subscription"
        pendingLabel="Canceling…"
        onConfirm={async () => {
          setCancelError(null);
          try {
            await onCancel();
          } catch (err) {
            setCancelError(billingErrorText(err));
            throw err;
          }
        }}
      >
        {cancelError ? (
          <Alert variant="destructive">
            <AlertCircle />
            <AlertTitle>The subscription was not canceled</AlertTitle>
            <AlertDescription>{cancelError}</AlertDescription>
          </Alert>
        ) : null}
      </ConfirmDialog>
    </Card>
  );
}

/** The text of the cancel dialog for one subscription. */
function cancelDescription(active: Subscription | null, otherRenews: boolean): string {
  const end = active?.currentPeriodEnd ? formatDate(active.currentPeriodEnd) : null;
  if (otherRenews) {
    return end
      ? `This subscription stops on ${end}. The workspace stays on Pro because another subscription renews. You can resume before that date.`
      : "This subscription stops at the end of the period. The workspace stays on Pro because another subscription renews. You can resume before then.";
  }
  return end
    ? `Pro stays on until ${end}. Then the workspace moves to the free plan. You can resume before that date.`
    : "The workspace moves to the free plan at the end of the period. You can resume before then.";
}
