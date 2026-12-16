import { useState } from "react";
import { type ErrorBoundaryProps } from "@pylonsync/react";
import { Button } from "@/components/ui/button";

// `app/error.tsx` is the error boundary for this segment. It catches a throw
// in any page or layout below it and renders with HTTP 500. It hydrates, so
// `reset()` and state work. The client gets only `{ message, digest }`; the
// stack stays in the dev overlay (PYLON_DEV_MODE) and the server logs.
export default function Error({ error, reset }: ErrorBoundaryProps) {
  const [tries, setTries] = useState(0);
  return (
    <main className="mx-auto flex max-w-lg flex-col gap-6 px-4 py-12">
      <section className="flex flex-col gap-2">
        <h1 className="text-2xl font-semibold tracking-tight">This page did not load</h1>
        <p className="text-muted-foreground">{error.message}</p>
        {error.digest ? (
          <p className="text-xs text-muted-foreground">
            Reference: <code>{error.digest}</code>
          </p>
        ) : null}
      </section>
      <div className="flex items-center gap-3">
        <Button
          onClick={() => {
            setTries((n) => n + 1);
            reset();
          }}
        >
          Try again
        </Button>
        {tries > 0 ? (
          <span className="text-sm text-muted-foreground">
            Tried {tries} {tries === 1 ? "time" : "times"}
          </span>
        ) : null}
      </div>
    </main>
  );
}
