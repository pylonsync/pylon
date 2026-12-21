import type { ReactNode } from "react";
import { Link, type PageAuth } from "@pylonsync/react";
import { Button } from "@/components/ui/button";
import { BrandMark } from "@/components/studio/brand-mark";
import { siteConfig } from "@/lib/site.config";

// `(studio)` is a route group: the folder name is not part of the URL, so
// `(studio)/page.tsx` serves `/`. This layout wraps only the pages in the
// group. /login sits outside it and renders without the top bar.
//
// The top bar: `auth.user_id` comes from the session cookie on the server
// before any HTML is sent, so "Signed in" or the Sign in button shows with no
// flash. The bar is h-14; the studio page fills the rest of the viewport.
interface LayoutProps {
  children: ReactNode;
  auth: PageAuth;
}

export default function StudioLayout({ children, auth }: LayoutProps) {
  const signedIn = Boolean(auth?.user_id) && !auth.user_id?.startsWith("guest_");
  const { brand } = siteConfig;

  return (
    <>
      <header className="flex h-14 items-center justify-between border-b bg-background px-4">
        <Link href="/" className="flex items-center gap-2 rounded-md">
          <BrandMark />
          <span className="text-[15px] font-semibold tracking-tight">{brand.name}</span>
        </Link>
        {signedIn ? (
          <span className="text-[13px] text-muted-foreground">Signed in</span>
        ) : (
          <Button variant="outline" className="rounded-full" render={<Link href="/login" />}>
            Sign in
          </Button>
        )}
      </header>
      {children}
    </>
  );
}
