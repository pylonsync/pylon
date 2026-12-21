"use client";

import { Link } from "@pylonsync/react";
import { ArrowUpRight, LogOut } from "lucide-react";
import { Avatar, AvatarFallback } from "@/components/ui/avatar";
import { Button, buttonVariants } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { cn } from "@/lib/utils";

/** The dashboard's top bar: the shop name, a link to the site, and the account menu. */
export function DashboardHeader({
  brandName,
  email,
  onSignOut,
}: {
  brandName: string;
  email: string;
  onSignOut: () => void;
}) {
  return (
    <header className="sticky top-0 z-30 border-b border-ink bg-cream">
      <div className="mx-auto flex h-14 w-full max-w-5xl items-center justify-between gap-4 px-6">
        <Link href="/" className="truncate font-display text-[26px] leading-none tracking-[0.02em]">
          {brandName}
        </Link>
        <div className="flex items-center gap-2">
          <Link
            href="/"
            className={cn(buttonVariants({ variant: "ghost" }), "text-[13px] text-muted-foreground max-sm:hidden")}
          >
            View site
            <ArrowUpRight />
          </Link>
          <DropdownMenu>
            <DropdownMenuTrigger render={<Button variant="ghost" size="icon-lg" aria-label="Account" />}>
              <Avatar>
                <AvatarFallback className="bg-ink font-display text-[18px] text-cream">
                  {(email.trim()[0] || "?").toUpperCase()}
                </AvatarFallback>
              </Avatar>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end" className="min-w-56">
              <DropdownMenuGroup>
                <DropdownMenuLabel className="truncate">{email || "Signed in"}</DropdownMenuLabel>
              </DropdownMenuGroup>
              <DropdownMenuSeparator />
              <DropdownMenuItem className="sm:hidden" render={<Link href="/" />}>
                <ArrowUpRight />
                View site
              </DropdownMenuItem>
              <DropdownMenuItem onSelect={onSignOut}>
                <LogOut />
                Sign out
              </DropdownMenuItem>
            </DropdownMenuContent>
          </DropdownMenu>
        </div>
      </div>
    </header>
  );
}
