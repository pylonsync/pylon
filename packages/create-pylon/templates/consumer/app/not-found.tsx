import { Link, type NotFoundProps } from "@pylonsync/react";
import { Compass } from "lucide-react";
import { Button } from "@/components/ui/button";
import { EmptyState } from "@/components/empty-state";

// `app/not-found.tsx` → rendered at HTTP 404 for any unmatched URL, and when a
// page calls `response.notFound()`.
export default function NotFound(_props: NotFoundProps) {
  return (
    <main className="grid min-h-svh place-items-center px-6">
      <EmptyState
        icon={<Compass />}
        title="This page is not available"
        description="The link may be broken, or the page may have been removed."
        action={<Button render={<Link href="/" />}>Back to the feed</Button>}
      />
    </main>
  );
}
