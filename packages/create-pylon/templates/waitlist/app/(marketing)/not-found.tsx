import { Link, type NotFoundProps } from "@pylonsync/react";
import { ArrowLeft } from "lucide-react";
import { Button } from "@/components/ui/button";

// `(marketing)/not-found.tsx` renders with HTTP 404 for a URL that matches no
// page, and when a page calls `response.notFound()`. A route group adds no URL
// prefix, so this is still the root 404 boundary, and it gets the marketing
// nav and footer.
export default function NotFound(_props: NotFoundProps) {
  return (
    <div className="mx-auto flex min-h-[60vh] w-full max-w-6xl flex-col justify-center gap-6 px-6">
      <div className="flex flex-col gap-3">
        <h1 className="font-display text-3xl font-bold tracking-tight">Page not found</h1>
        <p className="text-muted-foreground">No page exists at this address.</p>
      </div>
      <div>
        <Button variant="outline" size="lg" render={<Link href="/" />}>
          <ArrowLeft />
          Home
        </Button>
      </div>
    </div>
  );
}
