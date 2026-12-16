import type { ReactNode } from "react";
import { Separator } from "@/components/ui/separator";
import { OptionSelect } from "@/components/option-select";
import { PersonAvatar } from "@/components/person-avatar";
import { relativeTime } from "@/lib/format";
import { PRIORITIES, STATUSES, type Ticket } from "@/lib/tickets";

const STATUS_OPTIONS = STATUSES.map((status) => ({ value: status.id, label: status.label }));
const PRIORITY_OPTIONS = PRIORITIES.map((priority) => ({ value: priority.id, label: priority.label }));
/** The assignee option that means "nobody". */
const NOBODY = "unassigned";

export interface TicketPatch {
  status?: string;
  priority?: string;
  /** Null unassigns the ticket. */
  assigneeId?: string | null;
}

/**
 * The properties of one ticket, as selects, and the customer who wrote in.
 * The ticket page shows it in a side column on a wide screen and in a sheet
 * on a phone.
 */
export function TicketDetails({
  ticket,
  agents,
  userId,
  customer,
  openForCustomer,
  idPrefix = "ticket",
  onChange,
}: {
  ticket: Ticket;
  agents: Array<{ id: string; email: string; displayName?: string | null }>;
  /** The signed-in agent, marked "(you)" in the assignee list. */
  userId: string | null;
  customer: { name: string; email: string; company?: string | null } | null;
  /** Open tickets from the same customer, this one included. */
  openForCustomer: number;
  /** Keeps the field ids unique when the panel shows twice on one page. */
  idPrefix?: string;
  onChange: (patch: TicketPatch) => void;
}) {
  const assigneeOptions = [
    { value: NOBODY, label: "Unassigned" },
    ...agents.map((agent) => ({
      value: agent.id,
      label: `${agent.displayName || agent.email}${agent.id === userId ? " (you)" : ""}`,
    })),
  ];

  return (
    <div className="flex flex-col gap-5">
      <dl className="grid gap-4">
        <Fact label="Status" htmlFor={`${idPrefix}-status`}>
          <OptionSelect
            id={`${idPrefix}-status`}
            size="sm"
            value={ticket.status}
            options={STATUS_OPTIONS}
            onValueChange={(status) => status && onChange({ status })}
          />
        </Fact>
        <Fact label="Priority" htmlFor={`${idPrefix}-priority`}>
          <OptionSelect
            id={`${idPrefix}-priority`}
            size="sm"
            value={ticket.priority}
            options={PRIORITY_OPTIONS}
            onValueChange={(priority) => priority && onChange({ priority })}
          />
        </Fact>
        <Fact label="Assignee" htmlFor={`${idPrefix}-assignee`}>
          <OptionSelect
            id={`${idPrefix}-assignee`}
            size="sm"
            value={ticket.assigneeId ?? NOBODY}
            options={assigneeOptions}
            onValueChange={(id) => onChange({ assigneeId: id && id !== NOBODY ? id : null })}
          />
        </Fact>
        <Fact label="Opened">{relativeTime(ticket.createdAt)}</Fact>
      </dl>

      {customer ? (
        <>
          <Separator />
          <section aria-labelledby={`${idPrefix}-customer`} className="flex flex-col gap-3">
            <h3 id={`${idPrefix}-customer`} className="text-xs font-medium text-muted-foreground">
              Customer
            </h3>
            <div className="flex min-w-0 items-center gap-2.5">
              <PersonAvatar name={customer.name} />
              <div className="min-w-0 leading-tight">
                <p className="truncate font-medium">{customer.name}</p>
                {customer.company ? (
                  <p className="truncate text-xs text-muted-foreground">{customer.company}</p>
                ) : null}
              </div>
            </div>
            <a
              href={`mailto:${customer.email}`}
              className="truncate text-muted-foreground underline-offset-2 hover:text-foreground hover:underline"
            >
              {customer.email}
            </a>
            <p className="text-muted-foreground">
              {openForCustomer} open ticket{openForCustomer === 1 ? "" : "s"}
            </p>
          </section>
        </>
      ) : null}
    </div>
  );
}

function Fact({ label, htmlFor, children }: { label: string; htmlFor?: string; children: ReactNode }) {
  return (
    <div className="min-w-0">
      <dt className="text-xs font-medium text-muted-foreground">
        {htmlFor ? <label htmlFor={htmlFor}>{label}</label> : label}
      </dt>
      <dd className="mt-1 min-w-0 truncate">{children}</dd>
    </div>
  );
}
