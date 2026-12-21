"use client";

import { Sparkles } from "lucide-react";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { InputGroup, InputGroupAddon, InputGroupButton, InputGroupTextarea } from "@/components/ui/input-group";
import { Kbd, KbdGroup } from "@/components/ui/kbd";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import type { GenerationKind } from "@/lib/studio";

export interface PromptBarProps {
  prompt: string;
  onPromptChange: (prompt: string) => void;
  kind: GenerationKind;
  kinds: { id: GenerationKind; label: string }[];
  onKindChange: (kind: GenerationKind) => void;
  busy: boolean;
  error: string | null;
  placeholder: string;
  onGenerate: () => void;
}

/** The prompt box, the medium picker, and Generate. Cmd+Enter or Ctrl+Enter generates. */
export function PromptBar({
  prompt,
  onPromptChange,
  kind,
  kinds,
  onKindChange,
  busy,
  error,
  placeholder,
  onGenerate,
}: PromptBarProps) {
  const canGenerate = !busy && prompt.trim().length > 0;
  return (
    <div className="flex flex-col gap-3">
      <form
        onSubmit={(e) => {
          e.preventDefault();
          if (canGenerate) onGenerate();
        }}
      >
        <InputGroup className="rounded-2xl bg-card p-1 shadow-sm dark:bg-card">
          <InputGroupTextarea
            value={prompt}
            onChange={(e) => onPromptChange(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
                e.preventDefault();
                if (canGenerate) onGenerate();
              }
            }}
            rows={2}
            maxLength={1000}
            placeholder={placeholder}
            aria-label="Prompt"
            className="min-h-16 px-3 pt-2.5 text-base sm:text-[15px]"
          />
          <InputGroupAddon align="block-end" className="flex-wrap justify-between gap-2 px-2 pb-1.5">
            <ToggleGroup
              aria-label="Medium"
              variant="outline"
              size="sm"
              value={[kind]}
              onValueChange={(next: string[]) => {
                const picked = next[0] as GenerationKind | undefined;
                if (picked) onKindChange(picked);
              }}
            >
              {kinds.map((k) => (
                <ToggleGroupItem key={k.id} value={k.id} className="px-3">
                  {k.label}
                </ToggleGroupItem>
              ))}
            </ToggleGroup>
            <div className="flex items-center gap-2">
              <KbdGroup className="max-sm:hidden">
                <Kbd>⌘</Kbd>
                <Kbd>↵</Kbd>
              </KbdGroup>
              <InputGroupButton
                type="submit"
                variant="default"
                size="sm"
                // aria-disabled, not disabled: InputGroup dims itself when any child is disabled.
                aria-disabled={!canGenerate}
                className="h-8 rounded-full bg-brand px-4 text-white hover:bg-brand/90 aria-disabled:cursor-default aria-disabled:bg-muted aria-disabled:text-muted-foreground"
              >
                <Sparkles />
                {busy ? "Generating…" : "Generate"}
              </InputGroupButton>
            </div>
          </InputGroupAddon>
        </InputGroup>
      </form>
      {error ? (
        <Alert variant="destructive">
          <AlertDescription>{error}</AlertDescription>
        </Alert>
      ) : null}
    </div>
  );
}
