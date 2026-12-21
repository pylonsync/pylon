"use client";

import type { ReactNode } from "react";
import { ArrowUpRight } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Sheet,
  SheetContent,
  SheetDescription,
  SheetFooter,
  SheetHeader,
  SheetTitle,
} from "@/components/ui/sheet";
import { parseTags, STATUS_LABEL, type SubmissionRow, type SubmissionStatus } from "@/lib/directory";

/** All of a submission, next to the queue, with Approve and Reject. */
export function SubmissionSheet({
  submission,
  busy,
  onOpenChange,
  onApprove,
  onReject,
}: {
  /** The submission to show, or null for a closed sheet. */
  submission: SubmissionRow | null;
  busy: boolean;
  onOpenChange: (open: boolean) => void;
  onApprove: (submission: SubmissionRow) => void;
  onReject: (submission: SubmissionRow) => void;
}) {
  return (
    <Sheet open={submission !== null} onOpenChange={onOpenChange}>
      <SheetContent className="w-full sm:max-w-md">
        {submission ? (
          <>
            <SheetHeader>
              <SheetTitle className="[overflow-wrap:anywhere]">{submission.name}</SheetTitle>
              <SheetDescription>{submission.tagline || "No description."}</SheetDescription>
            </SheetHeader>
            <dl className="grid flex-1 content-start gap-4 overflow-y-auto px-4 text-sm">
              <Detail label="Status">
                <Badge variant="secondary">
                  {STATUS_LABEL[submission.status as SubmissionStatus] ?? submission.status}
                </Badge>
              </Detail>
              <Detail label="URL">
                <a
                  href={submission.url}
                  target="_blank"
                  rel="noopener noreferrer"
                  className="inline-flex items-center gap-1 break-all font-mono text-xs text-brand hover:underline"
                >
                  {submission.url}
                  <ArrowUpRight className="size-3.5 shrink-0" />
                </a>
              </Detail>
              <Detail label="Category">{submission.category}</Detail>
              <Detail label="Tags">
                {parseTags(submission.tags).join(", ") || <span className="text-muted-foreground">None</span>}
              </Detail>
              <Detail label="Notes">
                {submission.description || <span className="text-muted-foreground">None</span>}
              </Detail>
              <Detail label="Submitted by">
                {submission.submitterName}
                <span className="block font-mono text-xs text-muted-foreground">
                  {submission.submitterEmail}
                </span>
              </Detail>
              <Detail label="Submitted">{new Date(submission.createdAt).toLocaleString()}</Detail>
            </dl>
            {submission.status === "new" ? (
              <SheetFooter className="flex-row justify-end">
                <Button variant="outline" disabled={busy} onClick={() => onReject(submission)}>
                  Reject
                </Button>
                <Button disabled={busy} onClick={() => onApprove(submission)}>
                  {busy ? "Publishing…" : "Approve and publish"}
                </Button>
              </SheetFooter>
            ) : null}
          </>
        ) : null}
      </SheetContent>
    </Sheet>
  );
}

function Detail({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="grid min-w-0 gap-1">
      <dt className="text-xs font-medium text-muted-foreground">{label}</dt>
      <dd className="min-w-0 whitespace-pre-wrap [overflow-wrap:anywhere]">{children}</dd>
    </div>
  );
}
