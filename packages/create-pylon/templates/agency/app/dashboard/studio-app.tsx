"use client";

import { useEffect, useState } from "react";
import { callFn } from "@pylonsync/react";
import { useAuth } from "@pylonsync/client";
import { TriangleAlert } from "lucide-react";
import { SidebarInset, SidebarProvider } from "@/components/ui/sidebar";
import { Toaster } from "@/components/ui/toast";
import { EmptyState } from "@/components/empty-state";
import { OwnerOnly } from "@/components/studio/owner-only";
import { PanelSkeleton } from "@/components/studio/panel-skeleton";
import { StudioSidebar } from "@/components/studio/studio-sidebar";
import type { Section } from "@/components/studio/nav";
import type { OwnerInquiriesResult } from "@/lib/agency";
import { siteConfig } from "@/lib/site.config";
import { ClientsPanel } from "./clients-panel";
import { InvoicesPanel } from "./invoices-panel";
import { PipelinePanel } from "./pipeline-panel";
import { WorkPanel } from "./work-panel";
import { reportFailure } from "@/lib/report-failure";

type Access = { state: "checking" } | { state: "owner" } | { state: "denied" } | { state: "error"; message: string };

/**
 * The back office: the sidebar and one page. The whole back office is gated
 * to PYLON_OWNER_EMAIL. One owner-only call decides access; any other
 * account sees the owner-only notice.
 */
export function StudioApp({ section, email }: { section: Section; email: string }) {
  const { signOut } = useAuth();
  const [access, setAccess] = useState<Access>({ state: "checking" });

  useEffect(() => {
    let cancelled = false;
    (async () => {
      try {
        const probe = await callFn<OwnerInquiriesResult>("inquiriesForOwner", {});
        if (cancelled) return;
        if (!probe.authorized) return setAccess({ state: "denied" });
        // In `pylon dev` an empty back office gets demo leads, clients, and
        // invoices first (functions/seedStudioBackoffice.ts). On a deploy the
        // call returns without writing.
        await reportFailure("The demo data did not load", () => callFn("seedStudioBackoffice", {})).catch(() => {});
        if (!cancelled) setAccess({ state: "owner" });
      } catch (error) {
        if (!cancelled) setAccess({ state: "error", message: error instanceof Error ? error.message : String(error) });
      }
    })();
    return () => {
      cancelled = true;
    };
  }, []);

  function onSignOut() {
    void reportFailure("You are still signed in", async () => {
      await signOut();
      window.location.assign("/");
    }).catch(() => {});
  }

  return (
    <SidebarProvider className="h-dvh overflow-hidden">
      <StudioSidebar studioName={siteConfig.brand.name} email={email} section={section} onSignOut={onSignOut} />
      <SidebarInset className="min-w-0 overflow-y-auto">
        {access.state === "checking" ? <PanelSkeleton /> : null}
        {access.state === "denied" ? (
          <div className="p-4 md:p-8">
            <OwnerOnly email={email} />
          </div>
        ) : null}
        {access.state === "error" ? (
          <div className="p-4 md:p-8">
            <EmptyState className="border" icon={<TriangleAlert />} title="The back office did not load" description={access.message} />
          </div>
        ) : null}
        {access.state === "owner" ? <Panel section={section} /> : null}
      </SidebarInset>
      <Toaster />
    </SidebarProvider>
  );
}

function Panel({ section }: { section: Section }) {
  switch (section) {
    case "pipeline":
      return <PipelinePanel />;
    case "work":
      return <WorkPanel />;
    case "clients":
      return <ClientsPanel />;
    case "invoices":
      return <InvoicesPanel />;
  }
}
