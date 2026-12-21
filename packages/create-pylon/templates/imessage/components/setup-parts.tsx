"use client";

import { useState, type ReactNode } from "react";
import { Check, Circle, Copy } from "lucide-react";
import { Button } from "@/components/ui/button";

/** A check mark when a setting is set, a hollow circle when it is missing. */
export function StatusDot({ ok }: { ok: boolean }) {
  return ok ? (
    <Check className="mt-px size-4 shrink-0 text-ok" strokeWidth={2} aria-label="Set" />
  ) : (
    <Circle className="mt-px size-4 shrink-0 text-warn" strokeWidth={1.75} aria-label="Missing" />
  );
}

/** An environment variable or a command, in the monospace face. */
export function Code({ children }: { children: ReactNode }) {
  return <code className="rounded-[5px] bg-muted px-1 py-px font-mono text-[0.86em]">{children}</code>;
}

/** A URL to paste somewhere else, with a copy button. */
export function CopyLine({ value }: { value: string }) {
  const [copied, setCopied] = useState(false);
  return (
    <span className="mt-2 flex items-center gap-2 rounded-lg bg-muted py-1 pr-1 pl-2.5">
      <code className="min-w-0 flex-1 truncate font-mono text-[12px]">{value}</code>
      <Button
        type="button"
        variant="ghost"
        size="xs"
        onClick={() => {
          void navigator.clipboard?.writeText(value).then(() => {
            setCopied(true);
            setTimeout(() => setCopied(false), 1500);
          });
        }}
      >
        <Copy />
        {copied ? "Copied" : "Copy"}
      </Button>
    </span>
  );
}

/** One numbered step of a setup guide. */
export function Step({ n, children }: { n: number; children: ReactNode }) {
  return (
    <li className="flex gap-3 text-[13px] leading-relaxed">
      <span className="flex size-5 shrink-0 items-center justify-center rounded-full bg-foreground text-[11px] font-semibold text-background">
        {n}
      </span>
      <span className="min-w-0 flex-1">{children}</span>
    </li>
  );
}
