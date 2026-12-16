"use client";

import { Link } from "@pylonsync/react";
import { SquarePlus } from "lucide-react";
import {
  Sidebar,
  SidebarContent,
  SidebarGroup,
  SidebarGroupContent,
  SidebarHeader,
  SidebarMenu,
  SidebarMenuButton,
  SidebarMenuItem,
} from "@/components/ui/sidebar";
import type { Profile } from "@/lib/social";
import { NAV, isCurrent } from "./nav";
import { PersonAvatar } from "./person-avatar";

export interface AppNavProps {
  appName: string;
  pathname: string;
  /** The signed-in person's profile. Null until the guest session is ready. */
  profile: Profile | null;
  /** Opens the new-post dialog. Absent until the session is ready. */
  onCreate?: () => void;
}

/**
 * The sidebar from the md breakpoint up: icons only below xl, icons and
 * labels from xl. Phones use `MobileBars` instead.
 */
export function AppSidebar({ appName, pathname, profile, onCreate }: AppNavProps) {
  const profileHref = profile ? `/u/${profile.username}` : null;
  const onProfile = profileHref !== null && pathname === profileHref;
  return (
    <Sidebar collapsible="icon">
      <SidebarHeader className="pt-6 pb-6">
        <Link href="/" aria-label={`${appName} home`} className="flex h-10 items-center px-2">
          <span className="font-display text-[28px] leading-none italic group-data-[collapsible=icon]:hidden">
            {appName}
          </span>
          <span className="hidden font-display text-[28px] leading-none italic group-data-[collapsible=icon]:inline">
            {appName.charAt(0)}
          </span>
        </Link>
      </SidebarHeader>
      <SidebarContent>
        <SidebarGroup>
          <SidebarGroupContent>
            <SidebarMenu aria-label="Main" className="gap-1">
              {NAV.map((item) => {
                const current = isCurrent(item.href, pathname);
                return (
                  <SidebarMenuItem key={item.href}>
                    <SidebarMenuButton
                      size="lg"
                      tooltip={item.label}
                      isActive={current}
                      className="text-[15px] group-data-[collapsible=icon]:justify-center [&_svg]:size-6"
                      render={<Link href={item.href} aria-current={current ? "page" : undefined} />}
                    >
                      <item.icon strokeWidth={current ? 2.5 : 1.75} />
                      <span>{item.label}</span>
                    </SidebarMenuButton>
                  </SidebarMenuItem>
                );
              })}
              <SidebarMenuItem>
                <SidebarMenuButton
                  size="lg"
                  tooltip="Create"
                  // aria-disabled, not disabled: a disabled button gets no tooltip.
                  aria-disabled={!onCreate}
                  className="text-[15px] group-data-[collapsible=icon]:justify-center [&_svg]:size-6"
                  onClick={() => onCreate?.()}
                >
                  <SquarePlus strokeWidth={1.75} />
                  <span>Create</span>
                </SidebarMenuButton>
              </SidebarMenuItem>
              <SidebarMenuItem>
                <SidebarMenuButton
                  size="lg"
                  tooltip="Profile"
                  isActive={onProfile}
                  className="text-[15px] group-data-[collapsible=icon]:justify-center"
                  render={
                    <Link href={profileHref ?? "/"} aria-current={onProfile ? "page" : undefined} />
                  }
                >
                  <PersonAvatar profile={profile} size="xs" />
                  <span>Profile</span>
                </SidebarMenuButton>
              </SidebarMenuItem>
            </SidebarMenu>
          </SidebarGroupContent>
        </SidebarGroup>
      </SidebarContent>
    </Sidebar>
  );
}
