import { Link, type NotFoundProps } from "@pylonsync/react";
import { buttonVariants } from "@/components/ui/button";
import { cn } from "@/lib/utils";

// `(marketing)/not-found.tsx` → rendered at HTTP 404 for any unmatched URL
// (and when a page calls `response.notFound()`). It lives inside the
// `(marketing)` group on purpose: a group segment adds no URL prefix, so this
// is still the root 404 boundary, but it wraps in the marketing layout, so a
// missing URL gets the site nav and footer. The link is a client navigation.
export default function NotFound(_props: NotFoundProps) {
  return (
    <div className="mx-auto flex min-h-[60vh] max-w-3xl flex-col items-center justify-center gap-2 px-6 text-center text-cream">
      <h1 className="font-display text-[3rem] leading-none">404</h1>
      <p className="text-cream-2">This page does not exist.</p>
      <Link href="/" className={cn(buttonVariants({ size: "lg" }), "mt-4 h-10 rounded-full px-5")}>
        Back home
      </Link>
    </div>
  );
}
