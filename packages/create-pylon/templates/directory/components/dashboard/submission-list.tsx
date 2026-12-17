"use client";

import { Button } from "@/components/ui/button";
import { ToolMark } from "@/components/directory/tool-mark";
import { SubmissionActions } from "@/components/dashboard/submission-actions";
import { ago, type SubmissionRow } from "@/lib/directory";

/**
 * The submissions of one queue tab. Select a name to see the details; the row
 * menu has the actions.
 */
export function SubmissionList({
  submissions,
  busyIds,
  onOpen,
  onApprove,
  onReject,
}: {
  submissions: SubmissionRow[];
  busyIds: ReadonlySet<string>;
  onOpen: (submission: SubmissionRow) => void;
  onApprove: (submission: SubmissionRow) => void;
  onReject: (submission: SubmissionRow) => void;
}) {
  return (
    <ul className="border-t">
      {submissions.map((submission) => (
        <li
          key={submission.id}
          className="grid grid-cols-[auto_minmax(0,1fr)_auto] items-start gap-3 border-b py-4"
        >
          <ToolMark name={submission.name} />
          <div className="min-w-0">
            <div className="flex flex-wrap items-baseline gap-x-2">
              <Button
                variant="link"
                className="h-auto max-w-full min-w-0 shrink p-0 text-left text-[15px] font-semibold whitespace-normal text-foreground [overflow-wrap:anywhere]"
                onClick={() => onOpen(submission)}
              >
                {submission.name}
              </Button>
              <span className="font-mono text-xs text-muted-foreground">{submission.category}</span>
            </div>
            <p className="mt-0.5 text-sm leading-snug">{submission.tagline}</p>
            <p className="mt-1 truncate font-mono text-xs text-muted-foreground">
              {submission.submitterName} · {submission.submitterEmail} · {ago(submission.createdAt)}
            </p>
          </div>
          <div className="flex items-center gap-1">
            {submission.status === "new" ? (
              <Button
                size="sm"
                variant="outline"
                className="max-sm:hidden"
                disabled={busyIds.has(submission.id)}
                onClick={() => onApprove(submission)}
              >
                Approve
              </Button>
            ) : null}
            <SubmissionActions
              name={submission.name}
              url={submission.url}
              pending={submission.status === "new"}
              disabled={busyIds.has(submission.id)}
              onOpen={() => onOpen(submission)}
              onApprove={() => onApprove(submission)}
              onReject={() => onReject(submission)}
            />
          </div>
        </li>
      ))}
    </ul>
  );
}
