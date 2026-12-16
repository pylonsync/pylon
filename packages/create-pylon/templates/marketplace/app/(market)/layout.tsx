import type { ReactNode } from "react";
import { Link, type PageProps } from "@pylonsync/react";
import { buttonVariants } from "@/components/ui/button";
import { Toaster } from "@/components/ui/toast";
import { SearchForm } from "@/components/market/search-form";
import { AuthNav } from "../../client/AuthNav";
import { SellButton } from "../../client/SellSheet";
import { ThemeToggle } from "../../client/ThemeToggle";
import { cn } from "@/lib/utils";

// The layout for the marketplace pages: the header with search, the main
// column and the footer. `(market)` is a route group, so it does not show in
// the URL.
export default function MarketLayout({
  children,
  searchParams,
}: {
  children: ReactNode;
} & Partial<Pick<PageProps, "searchParams">>) {
  const query = typeof searchParams?.q === "string" ? searchParams.q.trim() : "";

  return (
    <>
      <a
        href="#main-content"
        className="fixed top-4 left-4 z-50 -translate-y-20 rounded-lg bg-foreground px-4 py-2 text-sm font-medium text-background transition-transform focus:translate-y-0"
      >
        Skip to content
      </a>
      <header className="sticky top-0 z-30 border-b bg-background/85 backdrop-blur-xl">
        <div className="mx-auto flex h-16 max-w-[1440px] items-center gap-3 px-4 sm:gap-6 sm:px-8">
          <Link href="/" translate="no" className="flex min-h-11 shrink-0 items-center gap-2" aria-label="Reprise home">
            <span
              aria-hidden="true"
              className="grid size-8 place-items-center rounded-full bg-foreground pb-0.5 font-display text-[22px] leading-none text-background"
            >
              r
            </span>
            <span className="font-display text-[26px] leading-none tracking-[-0.01em] max-sm:hidden">Reprise</span>
          </Link>

          <SearchForm
            id="header-search"
            defaultValue={query}
            placeholder="Search chairs, cameras, sellers, cities"
            className="hidden max-w-xl flex-1 md:block"
          />

          <nav aria-label="Primary navigation" className="ml-auto flex items-center gap-1 text-sm">
            <Link
              href="/me"
              className={cn(
                buttonVariants({ variant: "ghost" }),
                "h-10 rounded-full px-3 text-muted-foreground max-sm:hidden",
              )}
            >
              Dashboard
            </Link>
            <ThemeToggle />
            <AuthNav />
            <SellButton className="ml-1 h-10 rounded-full pr-4 pl-3" />
          </nav>
        </div>
      </header>
      <main id="main-content" className="mx-auto min-h-[calc(100dvh-8rem)] max-w-[1440px] px-4 sm:px-8">
        {children}
      </main>
      <footer className="mt-16 border-t">
        <div className="mx-auto flex max-w-[1440px] flex-col gap-2 px-4 py-8 text-sm text-muted-foreground sm:flex-row sm:items-center sm:justify-between sm:px-8">
          <p>
            <span className="font-display text-lg text-foreground">Reprise</span> · Pre-owned goods from independent
            sellers
          </p>
          <p className="text-xs">Built with Pylon. Listings are server-rendered. Offers and sold status sync live.</p>
        </div>
      </footer>
      <Toaster />
    </>
  );
}
