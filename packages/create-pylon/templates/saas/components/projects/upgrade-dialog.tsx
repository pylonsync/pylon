import { Check } from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { FREE_PROJECT_LIMIT, TRIAL_DAYS, planById } from "@/lib/plans";

/**
 * Shown when a server function answers LIMIT_REACHED. The one action goes to
 * Billing, which starts the trial checkout.
 */
export function UpgradeDialog({ open, onOpenChange }: { open: boolean; onOpenChange: (open: boolean) => void }) {
  const pro = planById("pro")!;
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>The free plan allows {FREE_PROJECT_LIMIT} active projects</DialogTitle>
          <DialogDescription>
            Archive a project, or upgrade to Pro for unlimited projects. Pro starts with a {TRIAL_DAYS}-day free
            trial.
          </DialogDescription>
        </DialogHeader>
        <ul className="space-y-1.5 text-sm">
          {pro.features.map((f) => (
            <li key={f} className="flex items-center gap-2">
              <Check className="size-3.5 text-brand" aria-hidden="true" />
              {f}
            </li>
          ))}
        </ul>
        <DialogFooter>
          <DialogClose render={<Button type="button" variant="outline" />}>Not now</DialogClose>
          <Button render={<a href="/dashboard/billing?upgrade=pro&interval=annual" />}>{pro.cta}</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
