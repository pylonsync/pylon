import type { ErrorBoundaryProps } from "@pylonsync/react";
import { TriangleAlert } from "lucide-react";
import { Button } from "@/components/ui/button";
import { EmptyState } from "@/components/empty-state";

// `app/error.tsx` → the global error boundary. At the app root (outside the
// `(marketing)` group), it catches a throw from any section (marketing, login,
// or the back office) and renders at HTTP 500 in the bare root shell. Hydrated:
// `reset()` tries the route again. The thrown error reaches the client as
// `{ message, digest }` only; the stack stays in the dev overlay and the
// server logs.
export default function Error({ error, reset }: ErrorBoundaryProps) {
  return (
    <div className="mx-auto flex min-h-[60vh] w-full max-w-3xl items-center px-6">
      <EmptyState
        icon={<TriangleAlert />}
        title="Something went wrong"
        description={error.digest ? `${error.message} Reference: ${error.digest}` : error.message}
        action={<Button onClick={reset}>Try again</Button>}
      />
    </div>
  );
}
