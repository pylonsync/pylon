import { Link, useRouter, type NotFoundProps } from "@pylonsync/react";
import { ArrowLeft } from "lucide-react";
import { Button } from "@/components/ui/button";

// `(marketing)/not-found.tsx` renders at HTTP 404 for an unmatched URL, and
// when a page calls `response.notFound()`. A group segment adds no URL
// prefix, so this is the root 404 boundary, and it renders inside the
// marketing layout with the site nav and footer. It hydrates, so the buttons
// use the client router. Not-found boundaries get the page props and no
// `reset`.
export default function NotFound(_props: NotFoundProps) {
  const router = useRouter();
  return (
    <div className="mx-auto w-full max-w-xl space-y-6 px-6 py-24">
      <section>
        <h1 className="text-2xl font-semibold tracking-tight">Page not found</h1>
        <p className="mt-2 text-muted-foreground">No page has this address.</p>
      </section>
      <div className="flex items-center gap-3">
        <Button onClick={() => router.back()} variant="outline">
          <ArrowLeft data-icon="inline-start" />
          Go back
        </Button>
        <Button render={<Link href="/" />}>Home</Button>
      </div>
    </div>
  );
}
