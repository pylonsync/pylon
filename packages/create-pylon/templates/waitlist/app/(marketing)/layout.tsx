import type { ReactNode } from "react";
import { Link, type PageAuth } from "@pylonsync/react";
import { Button } from "@/components/ui/button";
import { siteConfig } from "@/lib/site.config";
import { WRAP } from "@/components/marketing";

// `(marketing)` is a route group: the segment is not in the URL, so
// `(marketing)/page.tsx` still serves `/`, and this layout wraps only the pages
// in the group. A nav row on top and a footer row below, both from
// lib/site.config.ts. The server resolves `auth.user_id` from the session
// cookie before it sends HTML, so the nav shows "Dashboard" for the signed-in
// owner and "Sign in" for everyone else.
export default function MarketingLayout({
  children,
  auth,
}: {
  children: ReactNode;
  auth: PageAuth;
}) {
  // A guest session (minted by <EnsureGuest> for the live count) has a
  // `guest_…` user id. That is an anonymous visitor, not the owner.
  const signedIn = Boolean(auth?.user_id && !auth.user_id.startsWith("guest_"));
  const { brand } = siteConfig;

  return (
    <div className="flex min-h-dvh flex-col">
      <header>
        <div className={`${WRAP} flex h-16 items-center justify-between`}>
          <Link href="/" className="font-display text-[17px] font-bold tracking-tight">
            {brand.name}
          </Link>
          <nav aria-label="Site">
            <Button
              variant="ghost"
              className="text-muted-foreground"
              render={<Link href={signedIn ? "/dashboard" : "/login"} />}
            >
              {signedIn ? "Dashboard" : "Sign in"}
            </Button>
          </nav>
        </div>
      </header>

      <main className="flex-1">{children}</main>

      <SiteFooter />
    </div>
  );
}

function SiteFooter() {
  const { brand } = siteConfig;
  return (
    <footer className="border-t">
      <div
        className={`${WRAP} flex flex-col gap-3 py-6 font-mono-ui text-xs text-muted-foreground sm:flex-row sm:items-center sm:justify-between`}
      >
        <span>
          {brand.copyrightName} {new Date().getFullYear()}
        </span>
        <div className="flex flex-wrap items-center gap-x-5 gap-y-2">
          {brand.socials.map((social) => (
            <a key={social.label} href={social.href} className="transition-colors hover:text-foreground">
              {social.label}
            </a>
          ))}
          <a href={`mailto:${brand.email}`} className="transition-colors hover:text-foreground">
            {brand.email}
          </a>
          <a href="https://pylonsync.com" className="transition-colors hover:text-foreground">
            Built with Pylon
          </a>
        </div>
      </div>
    </footer>
  );
}
