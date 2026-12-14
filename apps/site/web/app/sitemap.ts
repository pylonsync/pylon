import { PRODUCT_SLUGS } from "@pylon-site/ui/lib/product-content";
import { SOLUTION_SLUGS } from "@pylon-site/ui/lib/solutions-content";
import { COMPARISONS_ENABLED, comparisonSlugs } from "@pylon-site/ui/lib/comparison-content";
import { SITE_URL } from "../lib/site";

type SitemapEntry = {
	url: string;
	lastModified?: string;
	changeFrequency?:
		| "always"
		| "hourly"
		| "daily"
		| "weekly"
		| "monthly"
		| "yearly"
		| "never";
	priority?: number;
};
type Sitemap = SitemapEntry[];

// app/sitemap.ts → served at /sitemap.xml. Enumerated from the IA content maps,
// so adding a /product, /solutions, or /vs page is picked up automatically — no
// hand-maintained XML.
//
// The canonical host is www, the same host as each page's `canonical`. An apex
// URL here would send the crawler through a 308 to a different URL.
const SITE = SITE_URL;

export default function sitemap(): Sitemap {
  const entries: Sitemap = [
    { url: `${SITE}/`, changeFrequency: "weekly", priority: 1 },
    // No /pricing — the framework is free, and Stack0 Cloud's plans live on
    // cloud.stack0.dev. The route still exists here only to 301 there.
    { url: `${SITE}/product`, changeFrequency: "weekly", priority: 0.9 },
    { url: `${SITE}/solutions`, changeFrequency: "monthly", priority: 0.8 },
    ...(COMPARISONS_ENABLED
      ? [
          {
            url: `${SITE}/vs`,
            changeFrequency: "monthly" as const,
            priority: 0.7,
          },
        ]
      : []),
    { url: `${SITE}/developers`, changeFrequency: "monthly", priority: 0.8 },
    {
      url: `${SITE}/developers/examples`,
      changeFrequency: "monthly",
      priority: 0.6,
    },
    { url: `${SITE}/skill`, changeFrequency: "monthly", priority: 0.7 },
    { url: `${SITE}/about`, changeFrequency: "monthly", priority: 0.6 },
    { url: `${SITE}/contact`, changeFrequency: "monthly", priority: 0.6 },
    { url: `${SITE}/privacy`, changeFrequency: "yearly", priority: 0.3 },
    { url: `${SITE}/terms`, changeFrequency: "yearly", priority: 0.3 },
  ];
  for (const slug of PRODUCT_SLUGS) {
    entries.push({
      url: `${SITE}/product/${slug}`,
      changeFrequency: "monthly",
      priority: 0.8,
    });
  }
  for (const slug of SOLUTION_SLUGS) {
    entries.push({
      url: `${SITE}/solutions/${slug}`,
      changeFrequency: "monthly",
      priority: 0.7,
    });
  }
  if (COMPARISONS_ENABLED) {
    for (const slug of comparisonSlugs()) {
      entries.push({
        url: `${SITE}/vs/${slug}`,
        changeFrequency: "monthly",
        priority: 0.7,
      });
    }
  }
  return entries;
}
