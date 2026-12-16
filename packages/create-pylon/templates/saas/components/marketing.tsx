import type { ReactNode } from "react";
import { Link } from "@pylonsync/react";
import { ArrowRight, Check } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import type { SitePage, Comparison } from "@/lib/site";
import { siteConfig } from "@/lib/site.config";

// The parts of the marketing pages. They render on the server and ship no
// client JS. A style change here changes every marketing page.

export { ProductShot, type ShotCrop } from "./product-shot";

// The container for the marketing site.
export const WRAP = "mx-auto w-full max-w-6xl px-4 sm:px-6";

/** The main call to action: a dark pill link with an arrow. */
export function PrimaryButton({
  href,
  children,
  className,
}: {
  href: string;
  children: ReactNode;
  className?: string;
}) {
  return (
    <Button size="lg" className={`group h-10 rounded-full pr-4 pl-5 ${className ?? ""}`} render={<Link href={href} />}>
      {children}
      <ArrowRight data-icon="inline-end" className="transition-transform group-hover:translate-x-0.5" />
    </Button>
  );
}

/** The second call to action: an outline pill link. */
export function SecondaryButton({ href, children }: { href: string; children: ReactNode }) {
  return (
    <Button size="lg" variant="outline" className="h-10 rounded-full px-4" render={<Link href={href} />}>
      {children}
    </Button>
  );
}

export function FeatureList({ items }: { items: { title: string; body: string }[] }) {
  return (
    <ul className="grid gap-x-8 gap-y-5 sm:grid-cols-2">
      {items.map((f) => (
        <li key={f.title} className="flex gap-3">
          <span className="mt-0.5 flex size-5 shrink-0 items-center justify-center rounded-full">
            <Check className="size-3" strokeWidth={2.5} aria-hidden="true" />
          </span>
          <span>
            <span className="block text-[14px] font-medium">{f.title}</span>
            <span className="mt-0.5 block text-[13.5px] leading-relaxed text-muted-foreground">{f.body}</span>
          </span>
        </li>
      ))}
    </ul>
  );
}

/** The heading block at the top of a marketing page. */
export function PageHero({
  title,
  summary,
  ctaHref,
  icon,
}: {
  title: string;
  summary: string;
  ctaHref?: string;
  icon?: ReactNode;
}) {
  return (
    <section className={`${WRAP} pt-16 pb-16 sm:pt-24`}>
      {icon ? (
        <span className="mb-6 flex size-10 items-center justify-center rounded-xl bg-background ring-1 ring-foreground/10 shadow-xs">
          {icon}
        </span>
      ) : null}
      <h1 className="max-w-3xl text-[2.5rem] leading-[1.05] font-semibold tracking-[-0.035em] text-balance sm:text-[3.25rem]">
        {title}
      </h1>
      <p className="mt-5 max-w-xl text-[17px] leading-relaxed text-muted-foreground">{summary}</p>
      {ctaHref ? (
        <div className="mt-8">
          <PrimaryButton href={ctaHref}>Get started</PrimaryButton>
        </div>
      ) : null}
    </section>
  );
}

/** Pill links to the other pages in the same group. */
export function SiblingLinks({ links }: { links: { href: string; label: string }[] }) {
  if (links.length === 0) return null;
  return (
    <nav aria-label="Related pages" className="mt-10 flex flex-wrap gap-2">
      {links.map((l) => (
        <Button key={l.href} variant="outline" size="sm" className="rounded-full" render={<Link href={l.href} />}>
          {l.label}
        </Button>
      ))}
    </nav>
  );
}

// A content page (solutions, resources, company): the heading, a grid of
// sections, and links to the other pages in the group.
export function ContentPage({
  page,
  siblings,
  basePath,
  ctaHref,
}: {
  page: SitePage;
  siblings: SitePage[];
  basePath: string;
  ctaHref: string;
}) {
  return (
    <div>
      <PageHero title={page.title} summary={page.summary} ctaHref={ctaHref} />
      <section className={`${WRAP} pb-20`}>
        <div className="grid gap-px overflow-hidden rounded-2xl bg-border ring-1 ring-border sm:grid-cols-3">
          {page.sections.map((s) => (
            <div key={s.title} className="bg-background p-6">
              <h2 className="text-[15px] font-semibold">{s.title}</h2>
              <p className="mt-2 text-[14px] leading-relaxed text-muted-foreground">{s.body}</p>
            </div>
          ))}
        </div>
        <SiblingLinks
          links={siblings
            .filter((s) => s.slug !== page.slug)
            .map((s) => ({ href: `${basePath}/${s.slug}`, label: s.navLabel }))}
        />
      </section>
    </div>
  );
}

// A comparison page: the heading, a row-by-row table, and links to the others.
export function ComparePage({
  cmp,
  all,
  ctaHref,
}: {
  cmp: Comparison;
  all: Comparison[];
  ctaHref: string;
}) {
  return (
    <div>
      <PageHero title={cmp.title} summary={cmp.summary} ctaHref={ctaHref} />
      <section className={`${WRAP} pb-20`}>
        <div className="overflow-hidden rounded-2xl ring-1 ring-border">
          <Table className="min-w-[520px] text-[14px]">
            <TableHeader>
              <TableRow className="bg-muted/50 hover:bg-muted/50">
                <TableHead className="px-5">
                  <span className="sr-only">Topic</span>
                </TableHead>
                <TableHead className="px-5 font-semibold">{siteConfig.brand.name}</TableHead>
                <TableHead className="px-5 text-muted-foreground">{cmp.competitor}</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {cmp.rows.map((r) => (
                <TableRow key={r.dim}>
                  <TableCell className="px-5 py-3.5 whitespace-normal text-muted-foreground">{r.dim}</TableCell>
                  <TableCell className="px-5 py-3.5 font-medium whitespace-normal">{r.acme}</TableCell>
                  <TableCell className="px-5 py-3.5 whitespace-normal text-muted-foreground">{r.them}</TableCell>
                </TableRow>
              ))}
            </TableBody>
          </Table>
        </div>
        <SiblingLinks
          links={all.filter((c) => c.slug !== cmp.slug).map((c) => ({ href: `/compare/${c.slug}`, label: c.navLabel }))}
        />
      </section>
    </div>
  );
}
