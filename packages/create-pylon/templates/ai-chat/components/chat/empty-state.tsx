"use client";

import type { ReactNode } from "react";
import { BookOpen } from "lucide-react";
import { Button } from "@/components/ui/button";
import { siteConfig } from "@/lib/site.config";
import { ProviderSetup } from "./setup";

export interface EmptyStateProps {
  // The composer, placed under the headline.
  composer: ReactNode;
  onPick: (prompt: string) => void;
  providerConfigured: boolean | null;
  exampleCount: number;
  onOpenExample?: () => void;
}

// The new-chat screen: headline, composer, starter prompts, and the setup
// steps while no provider key is configured. Below the md breakpoint the
// composer is docked at the bottom of the screen instead.
export function EmptyState({ composer, onPick, providerConfigured, exampleCount, onOpenExample }: EmptyStateProps) {
  const { chat } = siteConfig;
  return (
    <div className="mx-auto flex w-full max-w-[46rem] flex-col px-4 pb-10 pt-[max(10vh,3rem)] sm:px-6 md:pt-[16vh]">
      <h1 className="rise text-center font-serif text-[30px] font-normal leading-tight tracking-[-0.02em] text-ink sm:text-[38px]">
        {chat.emptyHeadline}
      </h1>

      <div className="rise mt-9 hidden [animation-delay:60ms] md:block">{composer}</div>

      <div className="rise mt-4 grid grid-cols-2 gap-2 [animation-delay:120ms] max-md:mt-8">
        {chat.suggestions.map((s) => (
          <Button
            key={s.title}
            variant="outline"
            onClick={() => onPick(s.prompt)}
            className="group/s h-auto min-w-0 flex-col items-start gap-0.5 rounded-2xl bg-transparent px-4 py-3 text-left whitespace-normal hover:bg-card hover:shadow-soft dark:bg-transparent"
          >
            <span className="block w-full truncate text-[14px] font-medium text-foreground">{s.title}</span>
            <span className="line-clamp-2 w-full text-[13px] font-normal text-muted-foreground transition-colors duration-300 group-hover/s:text-ink-2 sm:line-clamp-1">
              {s.prompt}
            </span>
          </Button>
        ))}
      </div>

      {providerConfigured === false ? (
        <div className="rise mt-8 space-y-3 [animation-delay:180ms]">
          <ProviderSetup />
          {exampleCount > 0 && onOpenExample ? (
            <Button
              variant="outline"
              onClick={onOpenExample}
              className="h-auto w-full justify-start gap-3 rounded-2xl bg-transparent px-4 py-3 text-left font-normal whitespace-normal hover:bg-card dark:bg-transparent"
            >
              <BookOpen className="text-muted-foreground" />
              <span className="flex-1 text-[13.5px] text-ink-2">Open an example conversation to see how replies look.</span>
            </Button>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}
