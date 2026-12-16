import { type ErrorBoundaryProps } from "@pylonsync/react";
import { Button } from "@/components/ui/button";

// `app/error.tsx` is the global error boundary. It is at the app root, outside
// the `(marketing)` group, so it catches a throw from any section and renders
// with HTTP 500 in the root shell. It hydrates, so `reset()` works. The client
// gets only `{ message, digest }`; the stack stays in the dev overlay and the
// server logs.
export default function Error({ error, reset }: ErrorBoundaryProps) {
  return (
    <div className="mx-auto flex min-h-[60vh] max-w-3xl flex-col items-center justify-center gap-6 px-6 text-center">
      <div className="flex flex-col gap-2">
        <h1 className="font-display text-2xl font-semibold tracking-tight">This page did not load</h1>
        <p className="text-muted-foreground">{error.message}</p>
        {error.digest ? (
          <p className="text-xs text-muted-foreground">
            Reference: <code>{error.digest}</code>
          </p>
        ) : null}
      </div>
      <Button size="lg" onClick={reset}>
        Try again
      </Button>
    </div>
  );
}
