import { Link, type NotFoundProps } from "@pylonsync/react";
import { Button } from "@/components/ui/button";

// `(studio)/not-found.tsx` → rendered at HTTP 404 for any unmatched URL (and
// when a page calls `response.notFound()`). It lives inside the `(studio)`
// group on purpose: a group segment adds no URL prefix, so this is still the
// root 404 boundary, but it wraps in the app-shell layout — a missing URL gets
// the top bar instead of a bare page. Hydrated, so the link is a client nav.
export default function NotFound(_props: NotFoundProps) {
  return (
    <div className="mx-auto flex min-h-[60vh] max-w-3xl flex-col items-center justify-center px-6 text-center">
      <h1 className="text-3xl font-semibold tracking-tight">404</h1>
      <p className="mt-2 text-muted-foreground">No page is at this address.</p>
      <Button size="lg" className="mt-6 rounded-full px-5" render={<Link href="/" />}>
        Back to the studio
      </Button>
    </div>
  );
}
