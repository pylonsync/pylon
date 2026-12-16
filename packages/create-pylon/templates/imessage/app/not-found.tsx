import { Link } from "@pylonsync/react";
import { Button } from "@/components/ui/button";

export default function NotFound() {
  return (
    <main className="flex min-h-dvh flex-col items-center justify-center gap-3 px-4 text-center">
      <h1 className="text-[22px] font-semibold tracking-[-0.02em]">Page not found</h1>
      <p className="text-[14px] text-muted-foreground">No page is at this address.</p>
      <Button variant="outline" render={<Link href="/" />}>
        Back to messages
      </Button>
    </main>
  );
}
