import type { Metadata } from "@pylonsync/react";
import { WRAP } from "@/components/marketing";
import { DirectoryBrowse } from "./directory-browse";
import { siteConfig } from "@/lib/site.config";

export const metadata: Metadata = {
  title: siteConfig.seo.title,
  description: siteConfig.seo.description,
  openGraph: { title: siteConfig.seo.title, description: siteConfig.seo.description, type: "website" },
};

// `app/page.tsx` → `/`. A short server-rendered intro (the headline and one
// line), then the client island (#browse): the search box, the category tabs,
// and the list, all driven by a LIVE faceted full-text search over the public
// Listing table. Copy comes from siteConfig; the listings seed on first visit.
// Doesn't read `auth`, so the public page stays cacheable.
export default function LandingPage() {
  const { intro } = siteConfig;
  return (
    <div className={`${WRAP} pt-10 pb-20 sm:pt-14`}>
      <h1 className="text-[1.75rem] leading-tight font-semibold tracking-[-0.02em] text-balance sm:text-[2.25rem]">
        {intro.headline}
      </h1>
      <p className="mt-2 max-w-2xl text-[15px] leading-relaxed text-muted-foreground">
        {intro.description}
      </p>
      <div id="browse" className="mt-6 scroll-mt-4">
        <DirectoryBrowse />
      </div>
    </div>
  );
}
