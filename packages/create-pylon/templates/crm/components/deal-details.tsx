import type { ReactNode } from "react";
import { Card, CardContent } from "@/components/ui/card";
import { OptionSelect } from "@/components/option-select";
import { PersonAvatar } from "@/components/person-avatar";
import { PIPELINE, closeDue, relativeTime, shortDate, type Deal } from "@/lib/pipeline";

const STAGE_OPTIONS = PIPELINE.map((stage) => ({ value: stage.id, label: stage.label }));

/** The facts of one deal, with the stage as a select. */
export function DealDetails({
  deal,
  owner,
  company,
  contact,
  onStageChange,
}: {
  deal: Deal & { createdAt?: string | null };
  owner: string | null;
  company: string | null;
  contact: { name: string; email?: string | null } | null;
  onStageChange: (stage: string) => void;
}) {
  const due = closeDue(deal);
  return (
    <Card size="sm">
      <CardContent>
        <dl className="grid grid-cols-2 gap-4 lg:grid-cols-1">
          <Fact label="Stage" htmlFor="deal-stage-select">
            <OptionSelect
              id="deal-stage-select"
              size="sm"
              value={deal.stage}
              options={STAGE_OPTIONS}
              onValueChange={(stage) => stage && onStageChange(stage)}
            />
          </Fact>
          <Fact label="Owner">{owner ? <Person name={owner} /> : "—"}</Fact>
          <Fact label="Company">{company ?? "—"}</Fact>
          <Fact label="Contact">
            {contact ? <Person name={contact.name} email={contact.email} /> : "—"}
          </Fact>
          <Fact label="Expected close">
            {deal.closeDate ? (
              <span className="flex items-center gap-2">
                <span className="tabular">{shortDate(deal.closeDate)}</span>
                {due ? (
                  <span
                    className={
                      due.tone === "overdue"
                        ? "text-xs font-medium text-destructive"
                        : "text-xs text-muted-foreground"
                    }
                  >
                    {due.label}
                  </span>
                ) : null}
              </span>
            ) : (
              "—"
            )}
          </Fact>
          <Fact label="Created">{relativeTime(deal.createdAt)}</Fact>
        </dl>
      </CardContent>
    </Card>
  );
}

function Fact({ label, htmlFor, children }: { label: string; htmlFor?: string; children: ReactNode }) {
  return (
    <div className="min-w-0">
      <dt className="text-xs font-medium text-muted-foreground">
        {htmlFor ? <label htmlFor={htmlFor}>{label}</label> : label}
      </dt>
      <dd className="mt-1 min-w-0 truncate text-sm">{children}</dd>
    </div>
  );
}

function Person({ name, email }: { name: string; email?: string | null }) {
  return (
    <span className="flex min-w-0 items-center gap-2">
      <PersonAvatar name={name} size="sm" />
      <span className="min-w-0">
        <span className="block truncate">{name}</span>
        {email ? (
          <a href={`mailto:${email}`} className="block truncate text-xs text-muted-foreground hover:text-foreground">
            {email}
          </a>
        ) : null}
      </span>
    </span>
  );
}
