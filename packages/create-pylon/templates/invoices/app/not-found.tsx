import { Link, useRouter, type NotFoundProps } from "@pylonsync/react";
import { FileQuestion } from "lucide-react";
import { Button } from "@/components/ui/button";
import { EmptyState } from "@/components/empty-state";

// `app/not-found.tsx` → rendered at HTTP 404 for any unmatched URL (and when
// a page calls `response.notFound()`). It's HYDRATED, so it's interactive:
// the buttons below use the client router. Not-found boundaries receive the
// standard page props (and, matching Next, no `reset`).
export default function NotFound(_props: NotFoundProps) {
  const router = useRouter();
  return (
    <main className="flex min-h-dvh items-center justify-center p-6">
      <EmptyState
        icon={<FileQuestion />}
        title="Page not found"
        description="The link is wrong, or the page was moved."
        action={
          <div className="flex gap-2">
            <Button variant="outline" onClick={() => router.back()}>
              Go back
            </Button>
            <Button render={<Link href="/" />}>Go to the invoices</Button>
          </div>
        }
      />
    </main>
  );
}
