import { Link, type Metadata, type PageProps } from "@pylonsync/react";
import { ArrowRight } from "lucide-react";
import {
  WRAP,
  FeatureList,
  PrimaryButton,
  ProductShot,
  SecondaryButton,
} from "@/components/marketing";
import { PricingTable } from "@/components/pricing-table";
import { FaqList } from "@/components/site/faq-list";
import { Button } from "@/components/ui/button";
import { siteConfig } from "@/lib/site.config";

// SEO metadata, rendered into <head> on the server. All copy lives in
// lib/site.config.ts; edit it there.
export const metadata: Metadata = {
  title: siteConfig.seo.title,
  description: siteConfig.seo.description,
};

// `(marketing)/page.tsx` → `/`. The landing page: hero with a product shot,
// one section per product, a customer quote, pricing, FAQ, and a closing
// call to action. It reads `auth` during the server render, so the buttons
// say "Get started" to visitors and "Open dashboard" to signed-in people on
// the first byte. The screenshots are captures of this app's own dashboard
// (public/screenshots, made by scripts/capture-screenshots.mjs).
export default function LandingPage({ auth }: PageProps) {
  const signedIn = Boolean(auth.user_id);
  const primaryHref = signedIn ? "/dashboard" : "/signup";
  const primaryLabel = signedIn ? "Open dashboard" : "Get started";
  const { hero, products, quote, pricing, faq, finalCta } = siteConfig;

  return (
    <div className="overflow-x-clip">
      {/* ============================ HERO ============================ */}
      <section className="relative">
        <div
          aria-hidden
          className="pointer-events-none absolute inset-x-0 top-0 h-[720px] bg-[radial-gradient(60%_55%_at_50%_0%,var(--brand-soft),transparent_70%)]"
        />
        <div
          aria-hidden
          className="pointer-events-none absolute inset-x-0 top-0 h-[720px] bg-[linear-gradient(to_right,color-mix(in_oklab,var(--foreground)_5%,transparent)_1px,transparent_1px),linear-gradient(to_bottom,color-mix(in_oklab,var(--foreground)_5%,transparent)_1px,transparent_1px)] bg-[size:56px_56px] [mask-image:radial-gradient(70%_60%_at_50%_0%,black,transparent_75%)]"
        />
        <div className={`${WRAP} relative pb-10 pt-14 sm:pt-20`}>
          <div className="mx-auto max-w-4xl text-center">
            <h1 className="text-balance text-[2.3rem] font-semibold leading-[1.04] tracking-[-0.04em] sm:text-[3.6rem]">
              {hero.headline}
            </h1>
            <p className="mx-auto mt-5 max-w-xl text-balance text-[17px] leading-relaxed text-muted-foreground sm:text-[18px]">
              {hero.subcopy}
            </p>
            <div className="mt-8 flex flex-wrap items-center justify-center gap-3">
              <PrimaryButton href={primaryHref}>{primaryLabel}</PrimaryButton>
              <SecondaryButton href="/pricing">See pricing</SecondaryButton>
            </div>
            <p className="mt-4 text-[13px] text-muted-foreground">{hero.note}</p>
          </div>
          <div className="relative mx-auto mt-12 max-w-[1120px] sm:mt-14">
            <ProductShot src={hero.screenshot} alt={hero.screenshotAlt} priority />
          </div>
        </div>
      </section>

      {/* ========================== PRODUCTS ========================== */}
      <section id="features" className="scroll-mt-20">
        {products.filter((p) => p.onLanding).map((p, i) => (
          <div key={p.slug} className={`${WRAP} py-16 sm:py-20`}>
            <div
              className={`grid items-center gap-10 lg:gap-14 ${
                i % 2 === 1
                  ? "lg:grid-cols-[minmax(0,1.3fr)_minmax(0,0.9fr)]"
                  : "lg:grid-cols-[minmax(0,0.9fr)_minmax(0,1.3fr)]"
              }`}
            >
              <div className={i % 2 === 1 ? "lg:order-2" : ""}>
                <span className="flex size-9 items-center justify-center rounded-xl bg-background shadow-xs ring-1 ring-foreground/10">
                  <p.icon className="size-[18px]" strokeWidth={1.75} />
                </span>
                <h2 className="mt-5 text-balance text-[1.9rem] font-semibold leading-[1.1] tracking-[-0.03em] sm:text-[2.4rem]">
                  {p.headline}
                </h2>
                <p className="mt-4 max-w-md text-[15.5px] leading-relaxed text-muted-foreground">{p.summary}</p>
                <div className="mt-8">
                  <FeatureList items={p.features} />
                </div>
                <Link
                  href={`/products/${p.slug}`}
                  className="group mt-8 inline-flex items-center gap-1.5 text-[14px] font-medium underline-offset-4 hover:underline"
                >
                  More about {p.title.toLowerCase()}
                  <ArrowRight className="size-4 transition-transform group-hover:translate-x-0.5" aria-hidden="true" />
                </Link>
              </div>
              <ProductShot
                src={p.screenshot}
                alt={p.screenshotAlt}
                crop={p.crop}
                className={i % 2 === 1 ? "lg:order-1" : ""}
              />
            </div>
          </div>
        ))}
      </section>

      {/* ============================ QUOTE =========================== */}
      {quote.quote ? (
        <section className="border-y bg-muted/50">
          <figure className={`${WRAP} py-20 sm:py-28`}>
            <blockquote className="mx-auto max-w-3xl text-balance text-center text-[1.6rem] font-medium leading-[1.3] tracking-[-0.02em] sm:text-[2.1rem]">
              &ldquo;{quote.quote}&rdquo;
            </blockquote>
            <figcaption className="mt-8 text-center text-[14px]">
              <span className="font-semibold">{quote.name}</span>
              <span className="text-muted-foreground"> · {quote.role}</span>
            </figcaption>
          </figure>
        </section>
      ) : null}

      {/* =========================== PRICING ========================== */}
      <section id="pricing" className={`${WRAP} scroll-mt-20 py-20 sm:py-28`}>
        <div className="mx-auto max-w-2xl text-center">
          <h2 className="text-[2rem] font-semibold tracking-[-0.03em] sm:text-[2.6rem]">
            {pricing.headline}
          </h2>
          <p className="mt-4 text-[15.5px] leading-relaxed text-muted-foreground">{pricing.body}</p>
        </div>
        <div className="mx-auto mt-12 max-w-4xl">
          <PricingTable signedIn={signedIn} />
        </div>
      </section>

      {/* ============================= FAQ ============================ */}
      <section id="faq" className={`${WRAP} scroll-mt-20 pb-20 sm:pb-28`}>
        <div className="grid gap-10 lg:grid-cols-[minmax(0,0.7fr)_minmax(0,1.3fr)]">
          <h2 className="text-[2rem] font-semibold tracking-[-0.03em] sm:text-[2.6rem]">{faq.headline}</h2>
          <FaqList items={faq.items} />
        </div>
      </section>

      {/* ========================= FINAL CTA ========================== */}
      <section className={`${WRAP} pb-20 sm:pb-28`}>
        <div className="relative overflow-hidden rounded-[28px] bg-foreground px-6 py-16 text-background text-center sm:px-12 sm:py-20">
          <div
            aria-hidden
            className="pointer-events-none absolute inset-0 bg-[radial-gradient(50%_80%_at_50%_0%,color-mix(in_srgb,var(--brand)_40%,transparent),transparent_70%)]"
          />
          <div className="relative">
            <h2 className="text-balance text-[2rem] font-semibold tracking-[-0.03em] sm:text-[2.6rem]">
              {finalCta.headline}
            </h2>
            <p className="mx-auto mt-4 max-w-lg text-[15.5px] leading-relaxed text-background/70">{finalCta.body}</p>
            <div className="mt-8 flex justify-center">
              <Button
                size="lg"
                className="group h-10 rounded-full bg-background pr-4 pl-5 text-foreground hover:bg-background/90"
                render={<Link href={primaryHref} />}
              >
                {signedIn ? "Open dashboard" : finalCta.cta}
                <ArrowRight data-icon="inline-end" className="transition-transform group-hover:translate-x-0.5" />
              </Button>
            </div>
          </div>
        </div>
      </section>
    </div>
  );
}
