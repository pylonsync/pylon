import { Check } from "lucide-react";
import { Button } from "@/components/ui/button";
import { TRIAL_DAYS, planById } from "@/lib/plans";
import { StepHeading } from "./wizard-frame";

/** Step 4: start the Pro trial in Stripe Checkout, or stay on the free plan. */
export function PlanStep({
  busy,
  onTrial,
  onFree,
}: {
  busy: boolean;
  onTrial: () => void;
  onFree: () => void;
}) {
  const pro = planById("pro")!;
  return (
    <div className="grid gap-5">
      <StepHeading title="Choose a plan">
        Use Pro free for {TRIAL_DAYS} days. To stop, cancel on the Billing page. The free plan stays.
      </StepHeading>
      <ul className="space-y-2 rounded-xl border bg-muted/40 p-4 text-sm">
        {pro.features.map((f) => (
          <li key={f} className="flex items-center gap-2">
            <Check className="size-3.5 text-brand" aria-hidden="true" />
            {f}
          </li>
        ))}
      </ul>
      <Button size="lg" className="w-full" onClick={onTrial} disabled={busy}>
        {busy ? "Opening…" : pro.cta}
      </Button>
      <Button variant="link" className="text-muted-foreground" onClick={onFree} disabled={busy}>
        Continue on the free plan
      </Button>
    </div>
  );
}
