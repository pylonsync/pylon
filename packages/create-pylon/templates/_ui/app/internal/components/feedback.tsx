"use client";

import * as React from "react";
import { CircleAlertIcon, InboxIcon, InfoIcon, PlusIcon } from "lucide-react";
import { Alert, AlertAction, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import {
  Empty,
  EmptyContent,
  EmptyDescription,
  EmptyHeader,
  EmptyMedia,
  EmptyTitle,
} from "@/components/ui/empty";
import { Progress, ProgressLabel, ProgressValue } from "@/components/ui/progress";
import { Skeleton } from "@/components/ui/skeleton";
import { Spinner } from "@/components/ui/spinner";
import { toast } from "@/components/ui/toast";
import { Example, Showcase } from "../showcase";

/** Status, results, loading and empty states. */
export function FeedbackShowcases() {
  return (
    <>
      <Showcase
        id="alert"
        title="Alert"
        source="components/ui/alert.tsx"
        description="Use an alert for a message about the page that stays until the cause goes away."
      >
        <Alert>
          <InfoIcon />
          <AlertTitle>The import is in progress.</AlertTitle>
          <AlertDescription>The new contacts show in the list when the import is complete.</AlertDescription>
        </Alert>
        <Alert variant="destructive">
          <CircleAlertIcon />
          <AlertTitle>The payment failed.</AlertTitle>
          <AlertDescription>The card ends in 4242. Update the card to keep the Team plan.</AlertDescription>
          <AlertAction>
            <Button size="sm" variant="outline">
              Update the card
            </Button>
          </AlertAction>
        </Alert>
      </Showcase>

      <Showcase
        id="toast"
        title="Toast"
        source="components/ui/toast.tsx"
        description="Use a toast to report the result of an action. The Toaster in the layout shows it."
      >
        <Example label="Types">
          <Button variant="outline" onClick={() => toast("The deal is saved.")}>
            Default
          </Button>
          <Button variant="outline" onClick={() => toast.success("Invoice INV-1042 is sent.")}>
            Success
          </Button>
          <Button
            variant="outline"
            onClick={() =>
              toast.error({
                title: "The invoice is not sent.",
                description: "The email address of the contact is not valid.",
              })
            }
          >
            Error
          </Button>
          <Button
            variant="outline"
            onClick={() =>
              toast({
                title: "The deal is archived.",
                action: { label: "Undo", onAction: () => toast("The deal is restored.") },
              })
            }
          >
            With an action
          </Button>
          <Button
            variant="outline"
            onClick={() =>
              toast.promise(new Promise((resolve) => setTimeout(resolve, 1500)), {
                loading: "Exporting 1,240 contacts",
                success: "The export is ready.",
              })
            }
          >
            Loading, then success
          </Button>
        </Example>
      </Showcase>

      <Showcase
        id="progress"
        title="Progress"
        source="components/ui/progress.tsx"
        description="Use a progress bar for a task with a known length, such as an upload."
      >
        <UploadProgress />
        <Progress value={100} aria-label="Done" />
      </Showcase>

      <Showcase
        id="spinner"
        title="Spinner"
        source="components/ui/spinner.tsx"
        description="Use a spinner for a short wait with no known length. For content, use a skeleton."
      >
        <Example label="Sizes and in a button">
          <Spinner className="size-3" />
          <Spinner />
          <Spinner className="size-6" />
          <Button disabled>
            <Spinner data-icon="inline-start" />
            Sending
          </Button>
        </Example>
      </Showcase>

      <Showcase
        id="skeleton"
        title="Skeleton"
        source="components/ui/skeleton.tsx"
        description="Use skeletons in the shape of the content while it loads."
      >
        <Example label="A row in a list">
          <div className="flex w-full max-w-sm items-center gap-3">
            <Skeleton className="size-10 rounded-full" />
            <div className="flex flex-1 flex-col gap-2">
              <Skeleton className="h-4 w-3/4" />
              <Skeleton className="h-4 w-1/2" />
            </div>
          </div>
        </Example>
        <Example label="A card">
          <div className="flex w-full max-w-sm flex-col gap-3 rounded-lg border p-4">
            <Skeleton className="h-5 w-1/3" />
            <Skeleton className="h-24 w-full" />
          </div>
        </Example>
      </Showcase>

      <Showcase
        id="empty"
        title="Empty"
        source="components/ui/empty.tsx"
        description="Use an empty state when a list has no items. Tell the user what to do next."
      >
        <Empty className="border border-dashed">
          <EmptyHeader>
            <EmptyMedia variant="icon">
              <InboxIcon />
            </EmptyMedia>
            <EmptyTitle>No invoices yet</EmptyTitle>
            <EmptyDescription>Create an invoice to bill a customer for a deal.</EmptyDescription>
          </EmptyHeader>
          <EmptyContent>
            <Button>
              <PlusIcon data-icon="inline-start" />
              New invoice
            </Button>
          </EmptyContent>
        </Empty>
      </Showcase>
    </>
  );
}

function UploadProgress() {
  const [value, setValue] = React.useState(35);
  React.useEffect(() => {
    const timer = setInterval(() => setValue((current) => (current >= 100 ? 10 : current + 5)), 600);
    return () => clearInterval(timer);
  }, []);
  return (
    <Progress value={value}>
      <ProgressLabel>Uploading contacts.csv</ProgressLabel>
      <ProgressValue className="ml-auto text-sm text-muted-foreground tabular-nums" />
    </Progress>
  );
}
