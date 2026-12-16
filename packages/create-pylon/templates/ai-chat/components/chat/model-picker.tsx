"use client";

import { Check, ChevronDown } from "lucide-react";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { InputGroupButton } from "@/components/ui/input-group";
import { siteConfig } from "@/lib/site.config";
import { findModel, modelAllowedFor } from "@/lib/chat";

/** The model menu in the composer. A guest sees the account-only models as disabled. */
export function ModelPicker({
  value,
  onChange,
  isGuest,
}: {
  value: string;
  onChange: (id: string) => void;
  isGuest: boolean;
}) {
  const current = findModel(value) ?? siteConfig.chat.models[0];
  return (
    <DropdownMenu>
      <DropdownMenuTrigger
        render={
          <InputGroupButton
            size="sm"
            aria-label={`Model: ${current.label}`}
            className="group/model gap-1 text-[13px] font-medium text-muted-foreground hover:text-foreground"
          />
        }
      >
        {current.label}
        <ChevronDown className="transition-transform duration-200 group-aria-expanded/model:rotate-180" />
      </DropdownMenuTrigger>
      <DropdownMenuContent side="top" align="start" className="w-72">
        <DropdownMenuGroup>
          <DropdownMenuLabel>Model</DropdownMenuLabel>
          {siteConfig.chat.models.map((m) => {
            const locked = !modelAllowedFor(m.id, isGuest);
            return (
              <DropdownMenuItem key={m.id} disabled={locked} onSelect={() => onChange(m.id)} className="items-start py-2">
                <span className="min-w-0 flex-1">
                  <span className="block text-[13.5px] font-medium">{m.label}</span>
                  <span className="block text-[12.5px] text-muted-foreground">
                    {locked ? "Sign in to use this model" : m.note}
                  </span>
                </span>
                {m.id === current.id ? <Check className="mt-0.5 text-brand" aria-label="Selected" /> : null}
              </DropdownMenuItem>
            );
          })}
        </DropdownMenuGroup>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
