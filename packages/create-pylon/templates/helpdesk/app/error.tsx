import { useState } from "react";
import { type ErrorBoundaryProps } from "@pylonsync/react";
import { TriangleAlert } from "lucide-react";
import { Button } from "@/components/ui/button";
import { EmptyState } from "@/components/empty-state";

// `app/error.tsx` → the error boundary for this segment. It catches a throw
// in any page/layout below it and renders at HTTP 500. It's HYDRATED, so
// this is a real interactive client component: `reset()` re-attempts the
// route, and useState/onClick work. The thrown error reaches the client as
// `{ message, digest }` only — the stack stays in the dev overlay
// (PYLON_DEV_MODE) and the server logs, never in the page.
export default function Error({ error, reset }: ErrorBoundaryProps) {
  const [tries, setTries] = useState(0);
  const retried = tries > 0 ? ` Tried again ${tries} ${tries === 1 ? "time" : "times"}.` : "";
  return (
    <main className="flex min-h-dvh items-center justify-center p-6">
      <EmptyState
        icon={<TriangleAlert />}
        title="Something went wrong"
        description={`${error.message}${error.digest ? ` Reference: ${error.digest}.` : ""}${retried}`}
        action={
          <Button
            onClick={() => {
              setTries((n) => n + 1);
              reset();
            }}
          >
            Try again
          </Button>
        }
      />
    </main>
  );
}
