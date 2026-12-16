import { Link, useRouter, type NotFoundProps } from "@pylonsync/react";
import { ArrowLeft } from "lucide-react";
import { Button } from "@/components/ui/button";

// `app/not-found.tsx` renders with HTTP 404 for a URL that matches no page,
// and when a page calls `response.notFound()`. It hydrates, so the buttons
// use the client router.
export default function NotFound(_props: NotFoundProps) {
  const router = useRouter();
  return (
    <main className="mx-auto flex max-w-lg flex-col gap-6 px-4 py-12">
      <section className="flex flex-col gap-2">
        <h1 className="text-2xl font-semibold tracking-tight">Page not found</h1>
        <p className="text-muted-foreground">No page exists at this address.</p>
      </section>
      <div className="flex items-center gap-3">
        <Button variant="outline" onClick={() => router.back()}>
          <ArrowLeft />
          Back
        </Button>
        <Button render={<Link href="/" />}>Home</Button>
      </div>
    </main>
  );
}
