import { type ErrorBoundaryProps } from "@pylonsync/react";
import { Button } from "@/components/ui/button";

// `app/error.tsx` → the GLOBAL error boundary. Sitting at the app root
// (outside the `(marketing)` group), it catches a throw from any section and
// renders at HTTP 500 in the bare root shell. `reset()` tries the route again.
// The thrown error reaches the client as `{ message, digest }` only; the
// stack stays in the dev overlay and the server logs.
export default function Error({ error, reset }: ErrorBoundaryProps) {
  return (
    <div className="mx-auto flex min-h-[60vh] max-w-3xl flex-col items-center justify-center gap-2 px-6 text-center">
      <h1 className="font-display text-[3rem] leading-none">Something went wrong</h1>
      <p className="text-muted-foreground">{error.message}</p>
      {error.digest ? (
        <p className="text-xs text-muted-foreground">
          Reference: <code>{error.digest}</code>
        </p>
      ) : null}
      <Button variant="secondary" size="lg" className="mt-4 px-5" onClick={reset}>
        Try again
      </Button>
    </div>
  );
}
