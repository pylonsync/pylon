import type { ReactNode } from "react";
import type { PageAuth } from "@pylonsync/react";
import { siteConfig } from "@/lib/site.config";
import { SiteFooter } from "@/components/site-footer";
import { SiteHeader } from "@/components/site-header";

// `(marketing)` is a ROUTE GROUP: the parens segment is stripped from every
// URL (so `(marketing)/page.tsx` still serves `/`), and this layout wraps
// only the pages inside the group with the nav and the footer, both driven by
// lib/site.config.ts. Routes outside the group (/login, /dashboard) bring
// their own chrome. `auth.user_id` is resolved on the server from the session
// cookie before any HTML is sent, so the nav shows "Dashboard" once the owner
// is signed in and "Sign in" otherwise.
interface LayoutProps {
  children: ReactNode;
  auth: PageAuth;
}

export default function MarketingLayout({ children, auth }: LayoutProps) {
  // A guest session (minted by <EnsureGuest> for the live search) has a
  // `guest_…` user id. That is an anonymous visitor, not the signed-in owner.
  const signedIn = Boolean(auth?.user_id && !auth.user_id.startsWith("guest_"));
  const { brand, intro } = siteConfig;

  return (
    <>
      <SiteHeader brandName={brand.name} submitLabel={intro.ctaLabel} signedIn={signedIn} />
      <main className="flex-1 bg-background">{children}</main>
      <SiteFooter
        blurb={brand.footerBlurb}
        socials={brand.socials}
        email={brand.email}
        copyrightName={brand.copyrightName}
      />
    </>
  );
}
