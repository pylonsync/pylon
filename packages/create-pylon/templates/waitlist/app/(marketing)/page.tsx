import { type Metadata } from "@pylonsync/react";
import { WRAP, FactList, ProductMock } from "@/components/marketing";
import { FaqList } from "@/components/faq";
import { SignupForm, LiveCount } from "./waitlist-hero";
import { siteConfig } from "@/lib/site.config";
import { launchLabel } from "@/lib/launch";

// The server renders the metadata into <head>, so the page is indexable. The
// copy lives in lib/site.config.ts: edit it there to rebrand.
export const metadata: Metadata = {
  title: siteConfig.seo.title,
  description: siteConfig.seo.description,
  openGraph: {
    title: siteConfig.seo.title,
    description: siteConfig.seo.description,
    type: "website",
  },
};

// `app/(marketing)/page.tsx` is `/`, a one-page launch site. The headline,
// product mock and facts are server HTML. The email form, the live count and
// the questions are client islands that hydrate in the browser.
//
// This page does not read `auth`, so it stays a public, cacheable render. The
// layout resolves the signed-in state for the nav.
export default function LandingPage() {
  const { hero, counter, mock, facts, faq } = siteConfig;
  const launch = launchLabel(hero.launchDate, Date.now());

  return (
    <div>
      <section
        className={`${WRAP} grid items-center gap-12 pt-16 pb-20 lg:grid-cols-[minmax(0,5fr)_minmax(0,6fr)] lg:gap-16 lg:pt-24 lg:pb-28`}
      >
        <div>
          <h1 className="font-display text-balance text-[2.5rem] font-bold leading-[1.02] tracking-[-0.02em] sm:text-[3.5rem]">
            {hero.headline}
          </h1>
          <p className="mt-6 max-w-md text-[17px] leading-relaxed text-muted-foreground">
            {hero.subcopy}
          </p>
          <div className="mt-8 max-w-md">
            <SignupForm hero={hero} showCountNote={counter.enabled} />
          </div>
          <div className="mt-8 flex flex-col gap-2 border-t pt-5">
            {counter.enabled ? (
              <LiveCount
                importedCount={counter.importedCount}
                label={counter.label}
                labelOne={counter.labelOne}
              />
            ) : null}
            {launch ? <p className="font-mono-ui text-[13px] text-primary">{launch}</p> : null}
          </div>
        </div>
        <ProductMock
          windowTitle={mock.windowTitle}
          sidebar={mock.sidebar}
          activeSidebarIndex={mock.activeSidebarIndex}
          rows={mock.rows}
        />
      </section>

      <section className={`${WRAP} pb-20`}>
        <h2 className="font-display text-2xl font-medium tracking-[-0.01em]">{facts.headline}</h2>
        <div className="mt-8">
          <FactList items={facts.items} />
        </div>
      </section>

      {faq && faq.items.length > 0 ? (
        <section className={`${WRAP} grid gap-8 pb-24 lg:grid-cols-[minmax(0,5fr)_minmax(0,6fr)] lg:gap-16`}>
          <h2 className="font-display text-2xl font-medium tracking-[-0.01em]">{faq.headline}</h2>
          <FaqList items={faq.items} />
        </section>
      ) : null}
    </div>
  );
}
