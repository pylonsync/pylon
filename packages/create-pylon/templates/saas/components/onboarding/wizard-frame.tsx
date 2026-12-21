import type { ReactNode } from "react";
import { AlertCircle } from "lucide-react";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Card, CardContent } from "@/components/ui/card";
import { BrandMark } from "@/components/brand-mark";
import { cn } from "@/lib/utils";

/** The onboarding page: the logo, the step bars, the step in a card, and an error. */
export function WizardFrame({
  step,
  steps,
  error,
  children,
}: {
  /** 0-based index of the current step. */
  step: number;
  steps: number;
  error: string | null;
  children: ReactNode;
}) {
  return (
    <div className="flex min-h-svh items-center justify-center bg-muted/40 px-4 py-12 sm:px-6">
      <div className="w-full max-w-md">
        <div className="mb-8 flex justify-center">
          <BrandMark />
        </div>
        <ol className="mb-6 flex items-center gap-2" aria-label={`Step ${step + 1} of ${steps}`}>
          {Array.from({ length: steps }, (_, i) => (
            <li
              key={i}
              aria-current={i === step ? "step" : undefined}
              className={cn("h-1.5 flex-1 rounded-full", i <= step ? "bg-primary" : "bg-border")}
            />
          ))}
        </ol>
        <Card className="shadow-lg">
          <CardContent className="grid gap-5 p-6 sm:p-8">
            {children}
            {error ? (
              <Alert variant="destructive" role="alert">
                <AlertCircle />
                <AlertDescription>{error}</AlertDescription>
              </Alert>
            ) : null}
          </CardContent>
        </Card>
        <p className="mt-4 text-center text-xs text-muted-foreground">
          Step {step + 1} of {steps}
        </p>
      </div>
    </div>
  );
}

/** The heading of one step. */
export function StepHeading({ title, children }: { title: string; children: ReactNode }) {
  return (
    <div>
      <h1 className="text-xl font-semibold tracking-tight">{title}</h1>
      <p className="mt-1 text-sm text-muted-foreground">{children}</p>
    </div>
  );
}
