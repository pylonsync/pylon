"use client";

import { Link } from "@pylonsync/react";
import { LayoutDashboard, LogOut } from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { PersonAvatar } from "@/components/market/person-avatar";
import { MarketProvider, useAuth } from "./MarketProvider";

// Sign-in state for the header. Signed out: a link to the dashboard, which
// shows the prefilled demo sign-in. Signed in: an account menu.
function Nav() {
  const { identity, signOut } = useAuth();
  if (!identity) {
    return (
      <Button variant="outline" className="h-10 rounded-full px-3.5" render={<Link href="/me" />}>
        Sign in
      </Button>
    );
  }
  return (
    <DropdownMenu>
      <DropdownMenuTrigger
        render={<Button variant="ghost" size="icon-lg" className="rounded-full" aria-label="Account" />}
      >
        <PersonAvatar name={identity.name} />
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="min-w-52">
        <DropdownMenuGroup>
          <DropdownMenuLabel className="truncate">{identity.name}</DropdownMenuLabel>
        </DropdownMenuGroup>
        <DropdownMenuSeparator />
        <DropdownMenuItem render={<Link href="/me" />}>
          <LayoutDashboard />
          Your market
        </DropdownMenuItem>
        <DropdownMenuItem onSelect={() => void signOut()}>
          <LogOut />
          Sign out
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

export function AuthNav() {
  return (
    <MarketProvider fallback={<span className="inline-block w-[72px]" />}>
      <Nav />
    </MarketProvider>
  );
}
