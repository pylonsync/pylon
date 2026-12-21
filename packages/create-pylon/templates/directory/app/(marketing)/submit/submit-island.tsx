"use client";

import { useState } from "react";
import { Link, callFn } from "@pylonsync/react";
import { CircleCheck } from "lucide-react";
import { Button } from "@/components/ui/button";
import { EmptyState } from "@/components/empty-state";
import { SubmitForm, type SubmissionDraft } from "@/components/submit-form";
import { siteConfig } from "@/lib/site.config";

// The "submit a tool" island. submitListing is a public mutation, so it works
// for anonymous visitors with no session. PRIVACY: the submission (with the
// submitter's email) goes to the deny-all Submission table. It is NOT public
// and never syncs to a browser. It shows in the directory only after the
// owner approves it from the dashboard.
export function SubmitIsland() {
  const { submit, categories } = siteConfig;
  const [sent, setSent] = useState(false);

  if (sent) {
    return (
      <EmptyState
        className="border"
        icon={<CircleCheck />}
        title="Submission received"
        description={submit.confirmationMessage}
        action={
          <div className="flex flex-wrap justify-center gap-2">
            <Button render={<Link href="/" />}>Back to the directory</Button>
            <Button variant="outline" onClick={() => setSent(false)}>
              Submit another tool
            </Button>
          </div>
        }
      />
    );
  }

  return (
    <SubmitForm
      categories={categories}
      onSubmit={async (draft: SubmissionDraft) => {
        try {
          await callFn<{ ok: boolean }>("submitListing", draft);
        } catch (err) {
          throw new Error(messageFor(err));
        }
        setSent(true);
      }}
    />
  );
}

function messageFor(err: unknown): string {
  const msg = err instanceof Error ? err.message : String(err);
  if (/valid email/i.test(msg)) return "Enter a valid email address.";
  if (/valid URL/i.test(msg)) return "Enter a valid URL that starts with https://.";
  if (/INVALID_ARGS/i.test(msg)) return "Fill in the required fields.";
  return "The submission failed. Try again.";
}
