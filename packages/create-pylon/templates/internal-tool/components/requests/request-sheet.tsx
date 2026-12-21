"use client";

import { useState, type ReactNode } from "react";
import { Check, Pencil, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Separator } from "@/components/ui/separator";
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from "@/components/ui/sheet";
import { ActivityTimeline } from "@/components/activity-timeline";
import { formatDate } from "@/lib/format";
import { categoryLabel, formatAmount, type ActivityRow, type RequestRow } from "@/lib/requests";
import { CommentBox } from "./comment-box";
import { StatusLabel } from "./status-label";

/**
 * One request beside the list: its fields, the decision, what happened, and
 * a comment box. An admin sees Approve and Reject while it is pending; the
 * requester sees Edit. The server checks both again.
 */
export function RequestSheet({
  request,
  activities,
  canDecide,
  canEdit,
  onOpenChange,
  onApprove,
  onReject,
  onEdit,
  onComment,
}: {
  /** The open request, or null when the sheet is closed. */
  request: RequestRow | null;
  /** The activity of this request, oldest first. */
  activities: ActivityRow[];
  canDecide: boolean;
  canEdit: boolean;
  onOpenChange: (open: boolean) => void;
  /** Rejects when the server refuses; the caller shows the error. */
  onApprove: () => Promise<void>;
  /** Opens the reject dialog. */
  onReject: () => void;
  onEdit: () => void;
  onComment: (text: string) => Promise<void>;
}) {
  return (
    <Sheet open={request !== null} onOpenChange={onOpenChange}>
      <SheetContent side="right" className="w-full gap-0 sm:max-w-md">
        {request ? (
          <>
            <SheetHeader className="border-b pr-12">
              <SheetTitle className="min-w-0 text-base leading-snug [overflow-wrap:anywhere]">
                {request.title}
              </SheetTitle>
              <SheetDescription>
                Filed by {request.requesterName} on {formatDate(request.createdAt)}
              </SheetDescription>
            </SheetHeader>
            <div className="flex min-h-0 flex-1 flex-col gap-6 overflow-y-auto p-4">
              <RequestFacts request={request} />
              {request.details ? (
                <p className="text-sm whitespace-pre-wrap [overflow-wrap:anywhere]">{request.details}</p>
              ) : null}
              {canDecide || canEdit ? (
                <SheetActions
                  key={request.id}
                  canDecide={canDecide}
                  canEdit={canEdit}
                  onApprove={onApprove}
                  onReject={onReject}
                  onEdit={onEdit}
                />
              ) : null}
              <Separator />
              <section aria-labelledby="activity-heading" className="flex flex-col gap-4">
                <h3 id="activity-heading" className="text-sm font-semibold">
                  Activity
                </h3>
                <ActivityTimeline activities={activities} />
                {/* A new request gets a new box, so a half-typed comment stays with its request. */}
                <CommentBox key={request.id} onComment={onComment} />
              </section>
            </div>
          </>
        ) : null}
      </SheetContent>
    </Sheet>
  );
}

function RequestFacts({ request }: { request: RequestRow }) {
  const facts: Array<[string, ReactNode]> = [
    ["Status", <StatusLabel key="status" status={request.status} />],
    ["Category", categoryLabel(request.category)],
    ["Amount", formatAmount(request.amountCents) || "None"],
  ];
  if (request.status !== "pending" && request.decidedByName) {
    facts.push(["Decided by", `${request.decidedByName}, ${formatDate(request.decidedAt)}`]);
  }
  if (request.decisionNote) facts.push(["Note", request.decisionNote]);
  return (
    <dl className="grid grid-cols-[7rem_minmax(0,1fr)] gap-x-3 gap-y-2.5 text-sm">
      {facts.map(([label, value]) => (
        <div key={label} className="contents">
          <dt className="text-muted-foreground">{label}</dt>
          <dd className="tabular min-w-0 [overflow-wrap:anywhere]">{value}</dd>
        </div>
      ))}
    </dl>
  );
}

function SheetActions({
  canDecide,
  canEdit,
  onApprove,
  onReject,
  onEdit,
}: {
  canDecide: boolean;
  canEdit: boolean;
  onApprove: () => Promise<void>;
  onReject: () => void;
  onEdit: () => void;
}) {
  const [approving, setApproving] = useState(false);
  return (
    <div className="flex flex-wrap gap-2">
      {canDecide ? (
        <>
          <Button
            disabled={approving}
            onClick={async () => {
              setApproving(true);
              try {
                await onApprove();
              } catch {
                // The caller shows the error. The request stays pending.
              } finally {
                setApproving(false);
              }
            }}
          >
            <Check />
            {approving ? "Approving…" : "Approve"}
          </Button>
          <Button variant="outline" disabled={approving} onClick={onReject}>
            <X />
            Reject
          </Button>
        </>
      ) : null}
      {canEdit ? (
        <Button variant="outline" onClick={onEdit}>
          <Pencil />
          Edit
        </Button>
      ) : null}
    </div>
  );
}
