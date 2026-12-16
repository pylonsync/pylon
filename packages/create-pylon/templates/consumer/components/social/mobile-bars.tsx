"use client";

import { Link } from "@pylonsync/react";
import { SquarePlus } from "lucide-react";
import { Button } from "@/components/ui/button";
import type { AppNavProps } from "./app-sidebar";
import { NAV, isCurrent } from "./nav";
import { PersonAvatar } from "./person-avatar";

/** Below the md breakpoint: a top bar with the name and Create, and a tab bar at the bottom. */
export function MobileBars({ appName, pathname, profile, onCreate }: AppNavProps) {
  const profileHref = profile ? `/u/${profile.username}` : "/";
  return (
    <>
      <header className="fixed inset-x-0 top-0 z-30 flex h-12 items-center justify-between border-b bg-background px-4 md:hidden">
        <Link href="/" className="font-display text-[26px] leading-none italic">
          {appName}
        </Link>
        <Button variant="ghost" size="icon" aria-label="Create" disabled={!onCreate} onClick={onCreate}>
          <SquarePlus className="size-6" strokeWidth={1.75} />
        </Button>
      </header>
      <nav
        aria-label="Main"
        className="fixed inset-x-0 bottom-0 z-30 flex h-12 items-center justify-around border-t bg-background pb-[env(safe-area-inset-bottom)] md:hidden"
      >
        {NAV.map((item) => {
          const current = isCurrent(item.href, pathname);
          return (
            <Button
              key={item.href}
              variant="ghost"
              size="icon-lg"
              aria-label={item.label}
              render={<Link href={item.href} aria-current={current ? "page" : undefined} />}
            >
              <item.icon className="size-6" strokeWidth={current ? 2.5 : 1.75} />
            </Button>
          );
        })}
        <Button variant="ghost" size="icon-lg" aria-label="Create" disabled={!onCreate} onClick={onCreate}>
          <SquarePlus className="size-6" strokeWidth={1.75} />
        </Button>
        <Button variant="ghost" size="icon-lg" aria-label="Profile" render={<Link href={profileHref} />}>
          <PersonAvatar profile={profile} size="xs" />
        </Button>
      </nav>
    </>
  );
}
