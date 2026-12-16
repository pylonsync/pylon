"use client";

import { ChevronsUpDown, LogOut } from "lucide-react";
import { Avatar, AvatarFallback } from "@/components/ui/avatar";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { SidebarFooter, SidebarMenu, SidebarMenuButton, SidebarMenuItem } from "@/components/ui/sidebar";

export type Account = { kind: "guest" } | { kind: "user"; email: string | null };

/** A guest sees a sign-in card; an account sees its email and a Sign out menu. */
export function AccountFooter({
  account,
  onSignIn,
  onSignOut,
}: {
  account: Account;
  onSignIn: () => void;
  onSignOut: () => void;
}) {
  if (account.kind === "guest") {
    return (
      <SidebarFooter className="border-t">
        <Card size="sm" className="gap-3 bg-background/70">
          <CardHeader>
            <CardTitle className="text-[13.5px]">You use a guest session</CardTitle>
            <CardDescription className="text-[12.5px] leading-relaxed">
              Chats are saved in this browser. Sign in to keep them on every device.
            </CardDescription>
          </CardHeader>
          <CardContent>
            <Button className="w-full" onClick={onSignIn}>
              Sign in or create account
            </Button>
          </CardContent>
        </Card>
      </SidebarFooter>
    );
  }

  const email = account.email ?? "Signed in";
  return (
    <SidebarFooter className="border-t">
      <SidebarMenu>
        <SidebarMenuItem>
          <DropdownMenu>
            <DropdownMenuTrigger
              render={
                <SidebarMenuButton size="lg" aria-label="Account">
                  <Avatar size="sm">
                    <AvatarFallback className="uppercase">{email.slice(0, 1)}</AvatarFallback>
                  </Avatar>
                  <span className="min-w-0 flex-1 truncate text-[13.5px]">{email}</span>
                  <ChevronsUpDown className="ml-auto text-muted-foreground" />
                </SidebarMenuButton>
              }
            />
            <DropdownMenuContent side="top" align="start" className="w-(--anchor-width) min-w-56">
              <DropdownMenuGroup>
                <DropdownMenuLabel className="truncate">{email}</DropdownMenuLabel>
              </DropdownMenuGroup>
              <DropdownMenuSeparator />
              <DropdownMenuItem onSelect={onSignOut}>
                <LogOut />
                Sign out
              </DropdownMenuItem>
            </DropdownMenuContent>
          </DropdownMenu>
        </SidebarMenuItem>
      </SidebarMenu>
    </SidebarFooter>
  );
}
