import type { ReactNode } from "react";
import { Link, type PageAuth } from "@pylonsync/react";
import { buttonVariants } from "@/components/ui/button";
import { cn } from "@/lib/utils";
import { siteConfig } from "@/lib/site.config";

// `(marketing)` is a ROUTE GROUP: the parens segment is stripped from every
// URL (so `(marketing)/page.tsx` still serves `/`), and this layout wraps only
// the pages inside the group — a slim nav and a footer, both driven by
// lib/site.config.ts. /login and /dashboard sit outside the group and render
// bare in the root shell. `auth.user_id` is resolved server-side from the
// session cookie before any HTML is sent, so the owner sees "Dashboard" and
// everyone else sees "Sign in" — no flash, no client fetch.
interface LayoutProps {
  children: ReactNode;
  auth: PageAuth;
}

const NAV_LINK = cn(buttonVariants({ variant: "ghost" }), "hidden text-[13px] text-cream-2 hover:bg-transparent hover:text-cream sm:inline-flex");

export default function MarketingLayout({ children, auth }: LayoutProps) {
  // A guest session (minted by <EnsureGuest> for the live picker) has a
  // `guest_…` user id — that's an anonymous visitor, NOT the signed-in owner,
  // so it shouldn't flip the nav to "Dashboard".
  const signedIn = Boolean(auth?.user_id && !auth.user_id.startsWith("guest_"));
  const { brand } = siteConfig;

  return (
    // The ink background sits behind the translucent nav, so the nav reads as
    // dark glass over the page instead of grey over the white body.
    <div className="flex min-h-screen flex-col bg-ink">
      {/* The nav sits over the hero photo: dark, translucent, cream type. */}
      <header className="sticky top-0 z-30 border-b border-border bg-ink/80 text-cream backdrop-blur">
        <div className="mx-auto flex h-16 max-w-6xl items-center justify-between px-6">
          <Link href="/" className="font-display text-[22px] tracking-tight">
            {brand.name}
          </Link>
          <nav className="flex items-center gap-1 sm:gap-2">
            <a href="/#menu" className={NAV_LINK}>
              Menu
            </a>
            <a href="/#visit" className={NAV_LINK}>
              Visit
            </a>
            {signedIn ? (
              <Link href="/dashboard" className={cn(buttonVariants({ variant: "outline" }), "rounded-full bg-transparent px-3.5 text-[13px]")}>
                Dashboard
              </Link>
            ) : (
              <>
                <Link href="/login" className={NAV_LINK}>
                  Sign in
                </Link>
                <a href="/#reserve" className={cn(buttonVariants(), "h-9 rounded-full px-4 text-[13px]")}>
                  {siteConfig.hero.ctaLabel}
                </a>
              </>
            )}
          </nav>
        </div>
      </header>

      <main className="flex-1">{children}</main>

      <SiteFooter />
    </div>
  );
}

function SiteFooter() {
  const { brand, location } = siteConfig;
  return (
    <footer className="border-t border-border bg-ink text-cream-2">
      <div className="mx-auto max-w-6xl px-6 py-14">
        <div className="flex flex-col items-start justify-between gap-8 sm:flex-row">
          <div className="max-w-sm">
            <Link href="/" className="font-display text-[26px] tracking-tight text-cream">
              {brand.name}
            </Link>
            <p className="mt-3 text-[13.5px] leading-relaxed">{brand.footerBlurb}</p>
          </div>
          <div className="text-[13.5px] leading-relaxed">
            <div className="font-medium text-cream">Visit</div>
            <p className="mt-2 max-w-[14rem]">{location.address}</p>
            <p className="mt-2">{location.phone}</p>
            <a href={`mailto:${brand.email}`} className="mt-1 inline-block transition-colors hover:text-cream">
              {brand.email}
            </a>
          </div>
        </div>
        <div className="mt-12 flex flex-col items-start justify-between gap-3 border-t border-border pt-6 text-[12px] sm:flex-row sm:items-center">
          <span>© {new Date().getFullYear()} {brand.copyrightName}</span>
          <span>
            Built with{" "}
            <a href="https://pylonsync.com" className="font-medium text-cream">
              Pylon
            </a>
          </span>
        </div>
      </div>
    </footer>
  );
}
