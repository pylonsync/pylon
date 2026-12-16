"use client";

import type * as React from "react";
import { Link, type Metadata } from "@pylonsync/react";
import {
  Sidebar,
  SidebarContent,
  SidebarGroup,
  SidebarHeader,
  SidebarInset,
  SidebarMenu,
  SidebarMenuButton,
  SidebarMenuItem,
  SidebarMenuSub,
  SidebarMenuSubButton,
  SidebarMenuSubItem,
  SidebarProvider,
  SidebarTrigger,
  useSidebar,
} from "@/components/ui/sidebar";
import { Toaster } from "@/components/ui/toast";
import {
  COMPONENT_SECTIONS,
  DESIGN_SECTIONS,
  type InternalSection,
} from "./sections";

// `/internal/*` is the reference for the design tokens and the components of
// this app. The product does not link to these pages and search engines do
// not index them. To restrict them to signed-in staff, read the `auth` prop
// here and call `response.notFound()`.
//
// The gallery chrome wraps only `/internal/design` and `/internal/components`.
// Another page under `/internal`, such as a full-screen stress view, renders
// as it is.
export const metadata: Metadata = {
  title: "Internal",
  robots: "noindex, nofollow",
};

interface InternalLayoutProps {
  children: React.ReactNode;
  pathname: string;
}

const GALLERY = ["/internal/design", "/internal/components"];

export default function InternalLayout({ children, pathname }: InternalLayoutProps) {
  if (!GALLERY.some((page) => pathname === page || pathname.startsWith(`${page}/`))) {
    return <>{children}</>;
  }
  return (
    <SidebarProvider>
      <InternalSidebar pathname={pathname} />
      <SidebarInset className="min-w-0">
        <header className="sticky top-0 z-10 flex h-12 items-center gap-2 border-b bg-background px-3 md:hidden">
          <SidebarTrigger />
          <span className="text-sm font-semibold tracking-tight">__APP_NAME__</span>
        </header>
        <div className="min-w-0 flex-1 px-4 py-8 md:px-10 md:py-10">
          <div className="mx-auto flex max-w-3xl flex-col">{children}</div>
        </div>
      </SidebarInset>
      <Toaster />
    </SidebarProvider>
  );
}

function InternalSidebar({ pathname }: { pathname: string }) {
  const { isMobile, setOpenMobile } = useSidebar();
  // A chosen link closes the sidebar sheet on a phone.
  const closeOnPhone = () => {
    if (isMobile) setOpenMobile(false);
  };
  const onDesign = pathname === "/internal/design";
  const onComponents = pathname === "/internal/components";

  return (
    <Sidebar>
      <SidebarHeader>
        <SidebarMenu>
          <SidebarMenuItem>
            <SidebarMenuButton
              className="font-semibold"
              render={<Link href="/" onClick={closeOnPhone} />}
            >
              __APP_NAME__
            </SidebarMenuButton>
          </SidebarMenuItem>
        </SidebarMenu>
      </SidebarHeader>
      <SidebarContent>
        <SidebarGroup>
          <SidebarMenu aria-label="Internal">
            <SidebarMenuItem>
              <SidebarMenuButton
                isActive={onDesign}
                render={
                  <Link
                    href="/internal/design"
                    onClick={closeOnPhone}
                    aria-current={onDesign ? "page" : undefined}
                  />
                }
              >
                Design
              </SidebarMenuButton>
              <SectionLinks
                page="/internal/design"
                sections={DESIGN_SECTIONS}
                onNavigate={closeOnPhone}
              />
            </SidebarMenuItem>
            <SidebarMenuItem>
              <SidebarMenuButton
                isActive={onComponents}
                render={
                  <Link
                    href="/internal/components"
                    onClick={closeOnPhone}
                    aria-current={onComponents ? "page" : undefined}
                  />
                }
              >
                Components
              </SidebarMenuButton>
              <SectionLinks
                page="/internal/components"
                sections={COMPONENT_SECTIONS}
                onNavigate={closeOnPhone}
              />
            </SidebarMenuItem>
          </SidebarMenu>
        </SidebarGroup>
      </SidebarContent>
    </Sidebar>
  );
}

interface SectionLinksProps {
  page: string;
  sections: InternalSection[];
  onNavigate: () => void;
}

/** The links to the sections of one internal page. */
function SectionLinks({ page, sections, onNavigate }: SectionLinksProps) {
  return (
    <SidebarMenuSub>
      {sections.map((section) => (
        <SidebarMenuSubItem key={section.id}>
          <SidebarMenuSubButton
            size="sm"
            render={<a href={`${page}#${section.id}`} onClick={onNavigate} />}
          >
            {section.title}
          </SidebarMenuSubButton>
        </SidebarMenuSubItem>
      ))}
    </SidebarMenuSub>
  );
}
