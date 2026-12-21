import type { ReactNode } from "react";
import { Link, type PageAuth } from "@pylonsync/react";
import { BrandMark } from "@/components/brand-mark";
import { SiteHeader } from "@/components/site/site-header";
import { PRODUCTS } from "@/lib/products";
import { SOLUTIONS, RESOURCES, COMPANY, COMPARISONS } from "@/lib/site";
import { siteConfig } from "@/lib/site.config";

// `(marketing)` is a route group: the parens segment is stripped from every
// URL (so `(marketing)/page.tsx` still serves `/`), and this layout wraps
// only the pages inside the group with the marketing nav and footer. The
// other sections bring their own layouts: `(auth)` the split-screen frame,
// `dashboard/` the sidebar shell.
//
// `auth.user_id` is resolved on the server from the session cookie before any
// HTML is sent, so the nav renders the right buttons on the first byte.
interface LayoutProps {
  children: ReactNode;
  auth: PageAuth;
}

// `<main>` is full-bleed; each page owns its container.
export default function MarketingLayout({ children, auth }: LayoutProps) {
  return (
    <>
      <SiteHeader signedIn={Boolean(auth?.user_id)} />
      <main className="flex-1">{children}</main>
      <SiteFooter />
    </>
  );
}

// Footer link groups, derived from the same data the pages use, so every
// link resolves to a real route.
type FooterGroupData = { title: string; links: { label: string; href: string }[] };

const FOOTER_GROUPS: FooterGroupData[] = [
  {
    title: "Product",
    links: [
      ...PRODUCTS.map((p) => ({ label: p.title, href: `/products/${p.slug}` })),
      { label: "Pricing", href: "/pricing" },
    ],
  },
  {
    title: "Solutions",
    links: [
      ...SOLUTIONS.map((s) => ({ label: s.navLabel, href: `/solutions/${s.slug}` })),
      ...COMPARISONS.map((c) => ({ label: c.navLabel, href: `/compare/${c.slug}` })),
    ],
  },
  {
    title: "Resources",
    links: RESOURCES.map((r) => ({ label: r.navLabel, href: `/resources/${r.slug}` })),
  },
  {
    title: "Company",
    links: COMPANY.map((c) => ({ label: c.navLabel, href: `/company/${c.slug}` })),
  },
];

function SiteFooter() {
  return (
    <footer className="border-t bg-background">
      <div className="mx-auto grid max-w-6xl gap-12 px-4 py-14 sm:px-6 lg:grid-cols-[minmax(0,1fr)_minmax(0,2fr)]">
        <div className="max-w-xs">
          <Link href="/" className="inline-flex">
            <BrandMark />
          </Link>
          <p className="mt-4 text-[13.5px] leading-relaxed text-muted-foreground">{siteConfig.brand.footerBlurb}</p>
          <div className="mt-5 flex items-center gap-4">
            {siteConfig.brand.socials.map((s) => (
              <a
                key={s.label}
                href={s.href}
                aria-label={s.label}
                className="text-muted-foreground transition-colors hover:text-foreground"
              >
                <svg width="16" height="16" viewBox="0 0 24 24" fill="currentColor" aria-hidden>
                  <path d={s.path} />
                </svg>
              </a>
            ))}
          </div>
        </div>
        <div className="grid grid-cols-2 gap-x-6 gap-y-10 sm:grid-cols-4">
          {FOOTER_GROUPS.map((g) => (
            <div key={g.title}>
              <div className="text-[13px] font-medium">{g.title}</div>
              <ul className="mt-3.5 space-y-2.5">
                {g.links.map((l) => (
                  <li key={l.href}>
                    <Link href={l.href} className="text-[13px] text-muted-foreground transition-colors hover:text-foreground">
                      {l.label}
                    </Link>
                  </li>
                ))}
              </ul>
            </div>
          ))}
        </div>
      </div>
      <div className="mx-auto max-w-6xl border-t px-4 py-6 text-[12.5px] text-muted-foreground sm:px-6">
        © {new Date().getFullYear()} {siteConfig.brand.copyrightName}
      </div>
    </footer>
  );
}
