import { Link, type NotFoundProps } from "@pylonsync/react";
import { FileQuestion } from "lucide-react";
import { Button } from "@/components/ui/button";
import { EmptyState } from "@/components/empty-state";
import { WRAP } from "@/components/marketing";

// `(marketing)/not-found.tsx` → rendered at HTTP 404 for any unmatched URL
// (and when a page calls `response.notFound()`). It lives inside the
// `(marketing)` group on purpose: a group segment adds no URL prefix, so this
// is still the root 404 boundary, but it wraps in the marketing layout, so a
// missing URL gets the site nav and footer. Hydrated, so the link is a client
// nav.
export default function NotFound(_props: NotFoundProps) {
  return (
    <div className={`${WRAP} py-20`}>
      <EmptyState
        icon={<FileQuestion />}
        title="Page not found"
        description="There is no page at this address."
        action={<Button render={<Link href="/" />}>Back to the directory</Button>}
      />
    </div>
  );
}
