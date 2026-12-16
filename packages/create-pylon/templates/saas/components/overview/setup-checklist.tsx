"use client";

import { Link } from "@pylonsync/react";
import { Check, ChevronRight, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Card, CardAction, CardHeader, CardTitle } from "@/components/ui/card";

export interface SetupState {
  orgId: string;
  hasProject: boolean;
  hasTeammate: boolean;
  hasBilling: boolean;
  canDismiss: boolean;
}

/** The getting-started steps, in order. */
export function setupSteps(state: SetupState) {
  return [
    { done: state.hasProject, label: "Create a project", href: "/dashboard/projects" },
    { done: state.hasTeammate, label: "Invite a teammate", href: "/dashboard/members" },
    { done: state.hasBilling, label: "Start the Pro trial", href: "/dashboard/billing" },
  ];
}

/**
 * "Get started" steps on the Overview. Each step comes from real data (a
 * project exists, a teammate or pending invite exists, Pro is active), so the
 * list ticks itself off. The parent hides it when all steps are done or an
 * owner or admin dismisses it.
 */
export function SetupChecklist({ state, onDismiss }: { state: SetupState; onDismiss: () => void }) {
  const steps = setupSteps(state);
  const doneCount = steps.filter((s) => s.done).length;
  return (
    <Card className="gap-0 py-0">
      <CardHeader className="border-b py-2.5">
        <CardTitle className="flex items-center gap-3 text-sm font-semibold">
          Get started
          <span className="font-mono text-xs font-normal tabular-nums text-muted-foreground">
            {doneCount}/{steps.length}
          </span>
        </CardTitle>
        {state.canDismiss ? (
          <CardAction>
            <Button variant="ghost" size="icon-sm" aria-label="Hide the setup steps" onClick={onDismiss}>
              <X />
            </Button>
          </CardAction>
        ) : null}
      </CardHeader>
      <ul className="grid divide-y sm:grid-cols-3 sm:divide-x sm:divide-y-0">
        {steps.map((s) => (
          <li key={s.label}>
            {s.done ? (
              <div className="flex items-center gap-2.5 px-4 py-3 text-[13px] text-muted-foreground">
                <span className="flex size-[18px] items-center justify-center rounded-full bg-brand text-white">
                  <Check className="size-3" strokeWidth={2.5} />
                </span>
                <span className="line-through">{s.label}</span>
                <span className="sr-only">(done)</span>
              </div>
            ) : (
              <Link
                href={s.href}
                className="group flex items-center gap-2.5 px-4 py-3 text-[13px] font-medium transition-colors outline-none hover:bg-muted/60 focus-visible:bg-muted/60"
              >
                <span className="size-[18px] rounded-full border-[1.5px] border-dashed border-muted-foreground/40" />
                {s.label}
                <ChevronRight className="ml-auto size-3.5 text-muted-foreground/60 transition-transform group-hover:translate-x-0.5" />
              </Link>
            )}
          </li>
        ))}
      </ul>
    </Card>
  );
}
