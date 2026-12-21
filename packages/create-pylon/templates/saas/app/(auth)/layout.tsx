import type { ReactNode } from "react";
import { Link, type PageAuth, type SsrResponse } from "@pylonsync/react";
import { BrandMark } from "@/components/brand-mark";
import { siteConfig } from "@/lib/site.config";

// `(auth)` route group: the split-screen frame for /login, /signup, and the
// password reset pages. The form is on the left, and a screenshot of the
// product is on the right (hidden on small screens). Each page supplies the
// heading, the switch link, and the form as `children`. The group segment
// adds no URL prefix, and these routes sit outside `(marketing)`, so the site
// nav and footer do not render here.
interface LayoutProps {
  children: ReactNode;
  auth: PageAuth;
  response: SsrResponse;
}

export default function AuthLayout({ children, auth, response }: LayoutProps) {
  // A signed-in person skips the auth screens. Gating here covers every page
  // in the group; `response.redirect` runs in the server render, so it is a
  // real 307 before any HTML is sent.
  if (auth.user_id) {
    response.redirect("/dashboard");
    return null;
  }
  return (
    <div className="grid min-h-svh bg-background lg:grid-cols-[minmax(0,1fr)_minmax(0,1.1fr)]">
      <div className="flex items-center justify-center px-4 py-12 sm:px-6">
        <div className="w-full max-w-[380px]">
          <Link href="/" className="inline-flex">
            <BrandMark size="lg" />
          </Link>
          {children}
        </div>
      </div>

      {/* A capture of this app's own task board, cropped so it runs off the
          right edge. */}
      <div className="relative hidden overflow-hidden bg-muted/60 lg:block">
        <div
          aria-hidden
          className="absolute inset-0 bg-[radial-gradient(70%_60%_at_30%_20%,var(--brand-soft),transparent_70%)]"
        />
        <div className="relative flex h-full flex-col justify-center py-16 pl-14">
          <p className="max-w-md text-2xl leading-snug font-semibold tracking-tight">{siteConfig.hero.headline}</p>
          <div className="mt-10 w-[900px] rounded-l-[20px] bg-foreground/[0.035] py-2 pl-2 ring-1 ring-foreground/[0.06]">
            <img
              src="/screenshots/board.png"
              alt={`A project board in ${siteConfig.brand.name}`}
              className="block w-full rounded-l-[14px] shadow-[0_0_0_1px_rgba(0,0,0,0.06),0_24px_48px_-24px_rgba(24,24,60,0.25)]"
            />
          </div>
        </div>
      </div>
    </div>
  );
}
