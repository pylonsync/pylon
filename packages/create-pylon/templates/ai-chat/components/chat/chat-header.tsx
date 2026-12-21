"use client";

import { SquarePen } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Separator } from "@/components/ui/separator";
import { SidebarTrigger } from "@/components/ui/sidebar";
import { modelLabel } from "@/lib/chat";
import type { ProviderStatus } from "@/lib/provider";

export interface ChatHeaderProps {
  title: string | null;
  isExample: boolean;
  // "Reconnecting" or "Offline" while the sync connection is down.
  connection: string | null;
  provider: ProviderStatus | null;
  model: string;
  onOpenSetup: () => void;
  onNew: () => void;
}

/** The bar above the thread: the sidebar toggle, the chat title, and the model status. */
export function ChatHeader({ title, isExample, connection, provider, model, onOpenSetup, onNew }: ChatHeaderProps) {
  return (
    <header className="z-10 flex h-14 shrink-0 items-center gap-2 px-3 sm:px-4">
      <SidebarTrigger className="size-9" aria-label="Toggle sidebar" />
      <Separator orientation="vertical" className="my-auto h-4 max-md:hidden" />
      <div className="flex min-w-0 flex-1 items-center gap-2">
        {title ? <p className="truncate text-[14.5px] font-medium">{title}</p> : null}
        {title && isExample ? <Badge variant="secondary">Example</Badge> : null}
      </div>
      {connection ? <Badge variant="secondary">{connection}</Badge> : null}
      <ModelStatus provider={provider} model={model} onOpenSetup={onOpenSetup} />
      <Button variant="ghost" size="icon-lg" onClick={onNew} aria-label="New chat" className="md:hidden">
        <SquarePen />
      </Button>
    </header>
  );
}

function ModelStatus({
  provider,
  model,
  onOpenSetup,
}: {
  provider: ProviderStatus | null;
  model: string;
  onOpenSetup: () => void;
}) {
  if (!provider) return null;
  if (!provider.configured) {
    return (
      <Button variant="outline" size="sm" onClick={onOpenSetup} className="rounded-full">
        <span className="size-1.5 rounded-full bg-warn" aria-hidden />
        No API key
      </Button>
    );
  }
  return (
    <Badge variant="outline" className="h-7 gap-2 rounded-full px-3 font-normal text-muted-foreground max-sm:hidden">
      <span className="size-1.5 rounded-full bg-ok" aria-hidden />
      {modelLabel(model)}
    </Badge>
  );
}
