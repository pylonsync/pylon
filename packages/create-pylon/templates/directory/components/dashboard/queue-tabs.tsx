"use client";

import { Inbox } from "lucide-react";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { EmptyState } from "@/components/empty-state";
import { SubmissionList } from "@/components/dashboard/submission-list";
import { STATUS_LABEL, type SubmissionRow, type SubmissionStatus } from "@/lib/directory";

const TABS: SubmissionStatus[] = ["new", "approved", "rejected"];

const EMPTY: Record<SubmissionStatus, string> = {
  new: "New submissions show here when they arrive.",
  approved: "Approved submissions show here.",
  rejected: "Rejected submissions show here.",
};

/** The review queue: one tab for each status, each with its count. */
export function QueueTabs({
  submissions,
  value,
  busyIds,
  onValueChange,
  onOpen,
  onApprove,
  onReject,
}: {
  submissions: SubmissionRow[];
  value: SubmissionStatus;
  busyIds: ReadonlySet<string>;
  onValueChange: (value: SubmissionStatus) => void;
  onOpen: (submission: SubmissionRow) => void;
  onApprove: (submission: SubmissionRow) => void;
  onReject: (submission: SubmissionRow) => void;
}) {
  const byStatus = (status: SubmissionStatus) => submissions.filter((s) => s.status === status);
  return (
    <Tabs
      value={value}
      onValueChange={(next) => {
        if (next === "new" || next === "approved" || next === "rejected") onValueChange(next);
      }}
      className="gap-4"
    >
      <TabsList variant="line" aria-label="Review queue">
        {TABS.map((status) => (
          <TabsTrigger key={status} value={status}>
            {STATUS_LABEL[status]}
            <span className="font-mono text-xs tabular-nums text-muted-foreground">
              {byStatus(status).length}
            </span>
          </TabsTrigger>
        ))}
      </TabsList>
      {TABS.map((status) => {
        const rows = byStatus(status);
        return (
          <TabsContent key={status} value={status}>
            {rows.length === 0 ? (
              <EmptyState
                className="border"
                icon={<Inbox />}
                title={status === "new" ? "Nothing to review" : `No ${STATUS_LABEL[status].toLowerCase()} submissions`}
                description={EMPTY[status]}
              />
            ) : (
              <SubmissionList
                submissions={rows}
                busyIds={busyIds}
                onOpen={onOpen}
                onApprove={onApprove}
                onReject={onReject}
              />
            )}
          </TabsContent>
        );
      })}
    </Tabs>
  );
}
