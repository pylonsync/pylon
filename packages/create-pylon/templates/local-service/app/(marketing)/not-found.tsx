import { Link, type NotFoundProps } from "@pylonsync/react";
import { buttonVariants } from "@/components/ui/button";
import { cn } from "@/lib/utils";

// `(marketing)/not-found.tsx` → rendered at HTTP 404 for any unmatched URL
// (and when a page calls `response.notFound()`). It lives inside the
// `(marketing)` group on purpose: a group segment adds no URL prefix, so this
// is still the root 404 boundary, but it wraps in the marketing layout — a
// missing URL gets the site nav + footer instead of a bare page. Hydrated, so
// the link is a client nav.
export default function NotFound(_props: NotFoundProps) {
  return (
    <div className="mx-auto flex min-h-[60vh] max-w-3xl bg-cream text-ink flex-col items-center justify-center px-6 text-center">
      <h1 className="font-display text-[5rem] leading-none">404</h1>
      <p className="mt-2 text-ink/70">This page does not exist.</p>
      <Link
        href="/"
        className={cn(buttonVariants({ variant: "secondary", size: "lg" }), "mt-6 h-11 px-6 font-display text-[20px] tracking-[0.04em]")}
      >
        Back home
      </Link>
    </div>
  );
}
