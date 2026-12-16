"use client";

import { useEffect, useRef, useState } from "react";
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

// The curator's review queue. Submission rows are private, so the queue loads
// through the owner-gated `submissionsForOwner`, and submitter PII travels only
// through that call. Two live signals load it again: the public Listing table
// (approving a submission adds a listing) and the QueueSignal row, whose
// version changes when a submission arrives or is decided in any tab.
export function DirectoryDashboard({ userEmail }: { userEmail: string }) {
  const { data: listings } = db.useQuery<{ id: string }>("Listing");
  const { data: signal } = db.useQuery<{ id: string; version: number }>("QueueSignal");
  const liveCount = listings.length;
  const queueVersion = signal[0]?.version ?? 0;

  const [submissions, setSubmissions] = useState<SubmissionRow[] | null>(null);
  const [denied, setDenied] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [tab, setTab] = useState<SubmissionStatus>("new");
  const [openId, setOpenId] = useState<string | null>(null);
  const [rejectingId, setRejectingId] = useState<string | null>(null);
  const seedTried = useRef(false);
  // The id of the newest load. An older load, including one that resumes
  // after seeding, does not replace what a newer one shows.
  const latestLoad = useRef(0);
  const latestRun = useRef<Promise<void>>(Promise.resolve());

  function load(): Promise<void> {
    const run = loadOnce();
    latestRun.current = run;
    return run;
  }

  /** Resolves when no load is running: the newest one, and any it started, are done. */
  async function loaded(): Promise<void> {
    let run: Promise<void>;
    do {
      run = latestRun.current;
      await run;
    } while (run !== latestRun.current);
  }

  async function loadOnce(): Promise<void> {
    const mine = ++latestLoad.current;
    try {
      const result = await callFn<OwnerSubmissionsResult>("submissionsForOwner", {});
      if (mine !== latestLoad.current) return;
      if (!result.authorized) {
        setDenied(true);
        return;
      }
      // In `pylon dev` an empty queue gets demo submissions
      // (functions/seedDemo.ts) once, before it shows. Only the owner gets
      // here, so a non-owner never calls seedDemo. On a deploy it writes nothing.
      if (!seedTried.current) {
        seedTried.current = true;
        if (result.submissions.length === 0) {
          const seeded = await reportFailure("The demo data did not load", () =>
            callFn<{ seeded: boolean }>("seedDemo", {}),
          ).catch(() => null);
          if (mine !== latestLoad.current) return;
          if (seeded?.seeded) return load();
        }
      }
      setSubmissions(result.submissions);
      setDenied(false);
      setError(null);
    } catch (err) {
      if (mine !== latestLoad.current) return;
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  useEffect(() => {
    void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [liveCount, queueVersion]);

  // Run one decision. On success, close the sheet only if it still shows this
  // submission. Success or failure, load the queue again: a CONFLICT means
  // another tab decided it first. The row stays busy until the queue shows
  // its new status, so it cannot be decided twice.
  async function decide(submission: SubmissionRow, run: () => Promise<void>) {
    setBusyId(submission.id);
    try {
      await run();
      setOpenId((current) => (current === submission.id ? null : current));
    } finally {
      void load();
      await loaded();
      setBusyId((current) => (current === submission.id ? null : current));
    }
  }

  function approve(submission: SubmissionRow) {
    return decide(submission, () =>
      reportFailure("The approval failed", async () => {
        await callFn("approveSubmission", { submissionId: submission.id });
        toast(`${submission.name} is live`, { description: "The listing is in the directory now." });
      }),
    );
  }

  function reject(submission: SubmissionRow) {
    return decide(submission, () =>
      reportFailure("The rejection failed", async () => {
        await callFn("rejectSubmission", { submissionId: submission.id });
        toast(`${submission.name} is rejected`);
      }),
    );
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
    const rejectable = submissions.find((s) => s.id === rejectingId && s.status === "new") ?? null;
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
          onReject={(s) => setRejectingId(s.id)}
        />
        <SubmissionSheet
          submission={open}
          busy={open !== null && busyId === open.id}
          onOpenChange={(next) => {
            if (!next) setOpenId(null);
          }}
          onApprove={(s) => void approve(s).catch(() => {})}
          onReject={(s) => setRejectingId(s.id)}
        />
        <RejectDialog
          name={rejectable?.name ?? null}
          onOpenChange={(next) => {
            // Clear the target only if it is still the one this dialog shows.
            if (!next) setRejectingId((current) => (current === rejectable?.id ? null : current));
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
