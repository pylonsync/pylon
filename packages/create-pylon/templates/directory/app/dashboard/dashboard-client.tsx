"use client";

import { useEffect, useState } from "react";
import { db, callFn } from "@pylonsync/react";
import { useAuth } from "@pylonsync/client";
import { CircleAlert } from "lucide-react";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Toaster, toast } from "@/components/ui/toast";
import { AccountMenu } from "@/components/dashboard/account-menu";
import { DashboardSkeleton } from "@/components/dashboard/dashboard-skeleton";
import { OwnerOnly } from "@/components/dashboard/owner-only";
import { QueueStats } from "@/components/dashboard/queue-stats";
import { QueueTabs } from "@/components/dashboard/queue-tabs";
import { RejectDialog } from "@/components/dashboard/reject-dialog";
import { SubmissionSheet } from "@/components/dashboard/submission-sheet";
import type { OwnerSubmissionsResult, SubmissionRow, SubmissionStatus } from "@/lib/directory";
import { reportFailure } from "@/lib/report-failure";

// The curator's review queue. Liveness rides the public Listing table:
// `db.useQuery("Listing")` re-renders when listings change (approving a
// submission creates one), and that same signal fetches the owner-gated
// `submissionsForOwner` again, so the queue stays current without a reload,
// while submitter PII only travels through the gated call.
export function DirectoryDashboard({ userEmail }: { userEmail: string }) {
  const { data: listings } = db.useQuery<{ id: string }>("Listing");
  const liveCount = listings.length;

  const [submissions, setSubmissions] = useState<SubmissionRow[] | null>(null);
  const [denied, setDenied] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [tab, setTab] = useState<SubmissionStatus>("new");
  const [openId, setOpenId] = useState<string | null>(null);
  const [rejecting, setRejecting] = useState<SubmissionRow | null>(null);
  const [seedDone, setSeedDone] = useState(false);

  async function load() {
    try {
      const result = await callFn<OwnerSubmissionsResult>("submissionsForOwner", {});
      if (!result.authorized) {
        setDenied(true);
      } else {
        setSubmissions(result.submissions);
        setDenied(false);
        setError(null);
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  // In `pylon dev` an empty queue gets demo submissions (functions/seedDemo.ts)
  // before the first load. On a deploy, or for a non-owner, the call writes
  // nothing.
  useEffect(() => {
    void reportFailure("The demo data did not load", () => callFn("seedDemo", {}))
      .catch(() => {})
      .finally(() => setSeedDone(true));
  }, []);

  useEffect(() => {
    if (!seedDone) return;
    void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [liveCount, seedDone]);

  async function approve(submission: SubmissionRow) {
    setBusyId(submission.id);
    try {
      await reportFailure("The approval failed", async () => {
        await callFn("approveSubmission", { submissionId: submission.id });
        await load();
        setOpenId(null);
        toast(`${submission.name} is live`, { description: "The listing is in the directory now." });
      });
    } finally {
      setBusyId(null);
    }
  }

  async function reject(submission: SubmissionRow) {
    setBusyId(submission.id);
    try {
      await reportFailure("The rejection failed", async () => {
        await callFn("rejectSubmission", { submissionId: submission.id });
        await load();
        setOpenId(null);
        toast(`${submission.name} is rejected`);
      });
    } finally {
      setBusyId(null);
    }
  }

  let body;
  if (denied) {
    body = <OwnerOnly email={userEmail} />;
  } else if (error) {
    body = (
      <Alert variant="destructive">
        <CircleAlert />
        <AlertTitle>The queue did not load</AlertTitle>
        <AlertDescription>{error}</AlertDescription>
      </Alert>
    );
  } else if (!submissions) {
    body = <DashboardSkeleton />;
  } else {
    const count = (status: SubmissionStatus) => submissions.filter((s) => s.status === status).length;
    const open = submissions.find((s) => s.id === openId) ?? null;
    // Only a new submission can be rejected, so the dialog closes when the
    // submission is decided in another tab.
    const rejectable = submissions.find((s) => s.id === rejecting?.id && s.status === "new") ?? null;
    body = (
      <div className="flex flex-col gap-8">
        <QueueStats pending={count("new")} approved={count("approved")} live={liveCount} />
        <QueueTabs
          submissions={submissions}
          value={tab}
          busyId={busyId}
          onValueChange={setTab}
          onOpen={(s) => setOpenId(s.id)}
          onApprove={(s) => void approve(s).catch(() => {})}
          onReject={setRejecting}
        />
        <SubmissionSheet
          submission={open}
          busy={open !== null && busyId === open.id}
          onOpenChange={(next) => {
            if (!next) setOpenId(null);
          }}
          onApprove={(s) => void approve(s).catch(() => {})}
          onReject={setRejecting}
        />
        <RejectDialog
          name={rejectable?.name ?? null}
          onOpenChange={(next) => {
            if (!next) setRejecting(null);
          }}
          onReject={async () => {
            if (rejectable) await reject(rejectable);
          }}
        />
      </div>
    );
  }

  return (
    <>
      <div className="flex flex-col gap-2 pb-8">
        <h1 className="text-2xl font-semibold tracking-tight sm:text-3xl">Review queue</h1>
        <p className="max-w-xl text-sm text-muted-foreground">
          New submissions arrive here. When you approve a submission, it goes into the directory.
        </p>
      </div>
      {body}
      <Toaster />
    </>
  );
}

/** The account menu in the dashboard header. Sign out goes to the home page. */
export function DashboardAccount({ email }: { email: string }) {
  const { signOut } = useAuth();
  return (
    <AccountMenu
      email={email}
      onSignOut={() =>
        void reportFailure("You are still signed in", async () => {
          await signOut();
          window.location.assign("/");
        }).catch(() => {})
      }
    />
  );
}
