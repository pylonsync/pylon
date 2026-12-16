"use client";

import { useState } from "react";
import { Check } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardFooter, CardHeader, CardTitle, CardAction } from "@/components/ui/card";
import { IntervalToggle, type BillingInterval } from "@/components/billing/interval-toggle";
import { PLANS, TRIAL_DAYS, annualSavingsPercent, formatPrice } from "@/lib/plans";
import { cn } from "@/lib/utils";

/**
 * The plan cards with a monthly or yearly choice. Used in the landing page's
 * pricing section and on /pricing. Prices come from lib/plans.ts, the same
 * catalog the Billing page and the server limit read.
 */
export function PricingTable({ signedIn }: { signedIn: boolean }) {
  const [interval, setBillingInterval] = useState<BillingInterval>("annual");
  const annual = interval === "annual";
  const savings = Math.max(...PLANS.map(annualSavingsPercent));
  return (
    <div>
      <div className="flex justify-center">
        <IntervalToggle value={interval} onChange={setBillingInterval} savingsPercent={savings} />
      </div>

      <div className="mt-10 grid gap-5 md:grid-cols-2">
        {PLANS.map((p) => {
          const featured = p.id === "pro";
          const perMonth = annual && p.annualPerMonth != null ? p.annualPerMonth : p.monthly;
          const href = signedIn
            ? featured
              ? `/dashboard/billing?upgrade=pro&interval=${interval}`
              : "/dashboard"
            : "/signup";
          return (
            <Card
              key={p.id}
              className={cn("rounded-[20px] [--card-spacing:--spacing(6)]", featured ? "ring-2 ring-foreground shadow-lg" : "bg-muted/50")}
            >
              <CardHeader>
                <CardTitle className="text-base font-semibold">{p.name}</CardTitle>
                <CardDescription>{p.tagline}</CardDescription>
                {featured ? (
                  <CardAction>
                    <Badge variant="outline">{TRIAL_DAYS}-day free trial</Badge>
                  </CardAction>
                ) : null}
              </CardHeader>
              <CardContent className="flex flex-1 flex-col gap-6">
                <div className="flex items-baseline gap-1">
                  <span className="text-[2.6rem] font-semibold tracking-[-0.03em] tabular-nums">
                    {formatPrice(perMonth)}
                  </span>
                  <span className="text-[13px] text-muted-foreground">
                    {p.monthly === 0 ? "forever" : `/ month${annual ? ", billed yearly" : ""}`}
                  </span>
                </div>
                <ul className="flex-1 space-y-3 text-[14px] text-muted-foreground">
                  {p.features.map((f) => (
                    <li key={f} className="flex items-center gap-2.5">
                      <Check className="size-4 shrink-0 text-brand" strokeWidth={2} aria-hidden="true" />
                      {f}
                    </li>
                  ))}
                </ul>
              </CardContent>
              <CardFooter className="border-0 bg-transparent pt-0">
                <Button
                  size="lg"
                  variant={featured ? "default" : "outline"}
                  className="h-10 w-full rounded-full"
                  render={<a href={href} />}
                >
                  {signedIn && featured ? "Upgrade to Pro" : p.cta}
                </Button>
              </CardFooter>
            </Card>
          );
        })}
      </div>
      <p className="mt-6 text-center text-xs text-muted-foreground">
        Prices are in USD. The trial needs a card. At the end of the trial, Stripe charges for the plan you chose,
        unless you cancel.
      </p>
    </div>
  );
}
