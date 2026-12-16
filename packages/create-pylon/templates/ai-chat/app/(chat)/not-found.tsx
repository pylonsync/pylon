import { Link, type NotFoundProps } from "@pylonsync/react";
import { Button } from "@/components/ui/button";

// Rendered at HTTP 404 for any unmatched URL.
export default function NotFound(_props: NotFoundProps) {
  return (
    <div className="flex min-h-dvh flex-col items-center justify-center bg-bg px-6 text-center">
      <h1 className="font-serif text-[34px] tracking-[-0.02em] text-ink">Page not found</h1>
      <p className="mt-2 text-[15px] text-ink-2">No page is at this address.</p>
      <Button size="lg" className="mt-7 rounded-full px-5" render={<Link href="/" />}>
        Start a new chat
      </Button>
    </div>
  );
}
