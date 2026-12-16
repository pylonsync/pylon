"use client";

import { useState } from "react";
import { Link } from "@pylonsync/react";
import { Menu } from "lucide-react";
import type { LucideIcon } from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  NavigationMenu,
  NavigationMenuContent,
  NavigationMenuItem,
  NavigationMenuLink,
  NavigationMenuList,
  NavigationMenuTrigger,
  navigationMenuTriggerStyle,
} from "@/components/ui/navigation-menu";
import { Separator } from "@/components/ui/separator";
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle, SheetTrigger } from "@/components/ui/sheet";
import { BrandMark } from "@/components/brand-mark";
import { PRODUCTS } from "@/lib/products";
import { siteConfig } from "@/lib/site.config";

type MenuItem = { icon: LucideIcon; title: string; desc: string; href: string };

// The product menu comes from the product list, so the menu and the
// /products/[slug] pages cannot drift.
const PRODUCT_MENU: MenuItem[] = PRODUCTS.map((p) => ({
  icon: p.icon,
  title: p.title,
  desc: p.tagline,
  href: `/products/${p.slug}`,
}));

const RESOURCES_MENU: MenuItem[] = siteConfig.resourcesMenu;

/**
 * The marketing nav. From `md` up: Product and Resources menus, Pricing, and
 * the account buttons. Below `md`: a menu button that opens the same links
 * in a sheet.
 */
export function SiteHeader({ signedIn }: { signedIn: boolean }) {
  return (
    <header className="sticky top-0 z-30 border-b border-foreground/[0.06] bg-background/75 pt-[env(safe-area-inset-top,0px)] backdrop-blur-xl">
      <div className="mx-auto flex h-14 max-w-6xl items-center justify-between gap-4 pr-[max(1rem,env(safe-area-inset-right))] pl-[max(1rem,env(safe-area-inset-left))] sm:px-6">
        <div className="flex items-center gap-4">
          <Link href="/" className="rounded-md outline-none focus-visible:ring-3 focus-visible:ring-ring/50">
            <BrandMark />
          </Link>
          <NavigationMenu className="max-md:hidden">
            <NavigationMenuList>
              <MenuGroup label="Product" items={PRODUCT_MENU} />
              <MenuGroup label="Resources" items={RESOURCES_MENU} />
              <NavigationMenuItem>
                <NavigationMenuLink render={<Link href="/pricing" />} className={navigationMenuTriggerStyle()}>
                  Pricing
                </NavigationMenuLink>
              </NavigationMenuItem>
            </NavigationMenuList>
          </NavigationMenu>
        </div>
        <div className="flex items-center gap-1.5">
          {signedIn ? (
            <Button className="rounded-full" render={<Link href="/dashboard" />}>
              Open dashboard
            </Button>
          ) : (
            <>
              <Button variant="ghost" className="rounded-full max-sm:hidden" render={<Link href="/login" />}>
                Log in
              </Button>
              <Button className="rounded-full" render={<Link href="/signup" />}>
                Get started
              </Button>
            </>
          )}
          <MobileMenu signedIn={signedIn} />
        </div>
      </div>
    </header>
  );
}

function MenuGroup({ label, items }: { label: string; items: MenuItem[] }) {
  return (
    <NavigationMenuItem>
      <NavigationMenuTrigger className="text-muted-foreground hover:text-foreground data-open:text-foreground">
        {label}
      </NavigationMenuTrigger>
      <NavigationMenuContent>
        <ul className="grid w-[340px] gap-0.5 p-1">
          {items.map((it) => (
            <li key={it.href}>
              <NavigationMenuLink render={<Link href={it.href} />} className="items-start gap-3 p-2.5">
                <span className="mt-0.5 flex size-8 shrink-0 items-center justify-center rounded-lg bg-background ring-1 ring-foreground/10">
                  <it.icon className="size-4" strokeWidth={1.75} />
                </span>
                <span className="min-w-0">
                  <span className="block text-sm font-medium">{it.title}</span>
                  <span className="block text-[13px] leading-snug text-muted-foreground">{it.desc}</span>
                </span>
              </NavigationMenuLink>
            </li>
          ))}
        </ul>
      </NavigationMenuContent>
    </NavigationMenuItem>
  );
}

function MobileMenu({ signedIn }: { signedIn: boolean }) {
  const [open, setOpen] = useState(false);
  const close = () => setOpen(false);
  return (
    <Sheet open={open} onOpenChange={setOpen}>
      <SheetTrigger render={<Button variant="ghost" size="icon" className="md:hidden" aria-label="Open menu" />}>
        <Menu />
      </SheetTrigger>
      <SheetContent side="right" className="w-[85vw] max-w-sm gap-0 overflow-y-auto">
        <SheetHeader>
          <SheetTitle>
            <BrandMark />
          </SheetTitle>
          <SheetDescription className="sr-only">Pages on this site</SheetDescription>
        </SheetHeader>
        <nav className="grid gap-6 px-4 pb-6">
          <MobileGroup title="Product" items={PRODUCT_MENU} onNavigate={close} />
          <MobileGroup title="Resources" items={RESOURCES_MENU} onNavigate={close} />
          <Link
            href="/pricing"
            onClick={close}
            className="rounded-lg px-2 py-2 text-[15px] font-medium transition-colors hover:bg-muted"
          >
            Pricing
          </Link>
          <Separator />
          <div className="grid gap-2">
            {signedIn ? (
              <Button size="lg" className="rounded-full" render={<Link href="/dashboard" onClick={close} />}>
                Open dashboard
              </Button>
            ) : (
              <>
                <Button size="lg" className="rounded-full" render={<Link href="/signup" onClick={close} />}>
                  Get started
                </Button>
                <Button size="lg" variant="outline" className="rounded-full" render={<Link href="/login" onClick={close} />}>
                  Log in
                </Button>
              </>
            )}
          </div>
        </nav>
      </SheetContent>
    </Sheet>
  );
}

function MobileGroup({ title, items, onNavigate }: { title: string; items: MenuItem[]; onNavigate: () => void }) {
  return (
    <div>
      <h2 className="mb-1 px-2 text-[13px] font-medium text-muted-foreground">{title}</h2>
      <ul className="grid">
        {items.map((it) => (
          <li key={it.href}>
            <Link
              href={it.href}
              onClick={onNavigate}
              className="flex items-center gap-3 rounded-lg px-2 py-2 text-[15px] transition-colors hover:bg-muted"
            >
              <it.icon className="size-4 text-muted-foreground" strokeWidth={1.75} />
              {it.title}
            </Link>
          </li>
        ))}
      </ul>
    </div>
  );
}
