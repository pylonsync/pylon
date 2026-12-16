"use client";

import { Link } from "@pylonsync/react";
import {
  Sidebar,
  SidebarContent,
  SidebarFooter,
  SidebarGroup,
  SidebarGroupContent,
  SidebarGroupLabel,
  SidebarHeader,
  SidebarMenu,
  SidebarMenuButton,
  SidebarMenuItem,
  useSidebar,
} from "@/components/ui/sidebar";
import { BrandMark } from "@/components/brand-mark";
import { ProjectMark } from "@/components/task-ui";
import { AccountMenu } from "./account-menu";
import { NAV, type NavItem, type NavKey, type ShellProject } from "./nav";
import { WorkspaceSwitcher, type WorkspaceOption } from "./workspace-switcher";

export interface AppSidebarProps {
  active: NavKey;
  /** The project whose board is open, if any. */
  activeProjectId?: string;
  workspace: {
    id: string;
    name: string;
    /** null until the switcher opens and the list loads. */
    options: WorkspaceOption[] | null;
  };
  /** Active projects, sorted by name. */
  projects: ShellProject[];
  user: { name: string; email: string };
  /** True in a fixture preview: the menus show but do not open. */
  preview?: boolean;
  onLoadWorkspaces: () => void;
  onSelectWorkspace: (id: string) => void;
  onCreateWorkspace: () => void;
  onViewSite: () => void;
  onSignOut: () => void;
}

/**
 * The dashboard navigation: the workspace, the pages, the active projects,
 * and the signed-in person. Below the `md` breakpoint the kit's Sidebar
 * shows it in a sheet.
 */
export function AppSidebar({
  active,
  activeProjectId,
  workspace,
  projects,
  user,
  preview,
  onLoadWorkspaces,
  onSelectWorkspace,
  onCreateWorkspace,
  onViewSite,
  onSignOut,
}: AppSidebarProps) {
  const { isMobile, setOpenMobile } = useSidebar();
  // A chosen link closes the phone sheet.
  const closeOnPhone = () => {
    if (isMobile) setOpenMobile(false);
  };
  const main = NAV.filter((n) => !n.group);
  const lower = NAV.filter((n) => n.group === "workspace");

  return (
    <Sidebar variant="inset">
      <SidebarHeader>
        <Link href="/" onClick={closeOnPhone} className="flex h-9 items-center px-2">
          <BrandMark size="sm" />
        </Link>
        <SidebarMenu>
          <SidebarMenuItem>
            <WorkspaceSwitcher
              activeId={workspace.id}
              activeName={workspace.name}
              workspaces={workspace.options}
              disabled={preview}
              onOpen={onLoadWorkspaces}
              onSelect={(id) => {
                closeOnPhone();
                onSelectWorkspace(id);
              }}
              onCreate={() => {
                closeOnPhone();
                onCreateWorkspace();
              }}
            />
          </SidebarMenuItem>
        </SidebarMenu>
      </SidebarHeader>

      <SidebarContent>
        <SidebarGroup>
          <SidebarGroupContent>
            <NavList items={main} active={activeProjectId ? undefined : active} onNavigate={closeOnPhone} label="Main" />
          </SidebarGroupContent>
        </SidebarGroup>

        {projects.length > 0 ? (
          <SidebarGroup>
            <SidebarGroupLabel>Active projects</SidebarGroupLabel>
            <SidebarGroupContent>
              <SidebarMenu aria-label="Active projects">
                {projects.map((p) => {
                  const current = p.id === activeProjectId;
                  return (
                    <SidebarMenuItem key={p.id}>
                      <SidebarMenuButton
                        size="sm"
                        isActive={current}
                        render={
                          <Link
                            href={`/dashboard/projects/${p.id}`}
                            onClick={closeOnPhone}
                            aria-current={current ? "page" : undefined}
                            title={p.name}
                          />
                        }
                      >
                        <ProjectMark name={p.name} className="size-[18px] text-[8.5px]" />
                        <span>{p.name}</span>
                      </SidebarMenuButton>
                    </SidebarMenuItem>
                  );
                })}
              </SidebarMenu>
            </SidebarGroupContent>
          </SidebarGroup>
        ) : null}

        <SidebarGroup>
          <SidebarGroupLabel>Workspace</SidebarGroupLabel>
          <SidebarGroupContent>
            <NavList items={lower} active={active} onNavigate={closeOnPhone} label="Workspace" />
          </SidebarGroupContent>
        </SidebarGroup>
      </SidebarContent>

      <SidebarFooter>
        <SidebarMenu>
          <SidebarMenuItem>
            <AccountMenu
              name={user.name}
              email={user.email}
              disabled={preview}
              onViewSite={onViewSite}
              onSignOut={onSignOut}
            />
          </SidebarMenuItem>
        </SidebarMenu>
      </SidebarFooter>
    </Sidebar>
  );
}

function NavList({
  items,
  active,
  onNavigate,
  label,
}: {
  items: NavItem[];
  active?: NavKey;
  onNavigate: () => void;
  label: string;
}) {
  return (
    <SidebarMenu aria-label={label}>
      {items.map((item) => {
        const current = item.key === active;
        return (
          <SidebarMenuItem key={item.key}>
            <SidebarMenuButton
              isActive={current}
              className="data-active:shadow-xs data-active:ring-1 data-active:ring-sidebar-border"
              render={
                <Link href={item.href} onClick={onNavigate} aria-current={current ? "page" : undefined} />
              }
            >
              <item.icon />
              <span>{item.label}</span>
            </SidebarMenuButton>
          </SidebarMenuItem>
        );
      })}
    </SidebarMenu>
  );
}
