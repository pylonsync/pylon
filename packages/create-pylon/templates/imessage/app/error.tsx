"use client";

import type { ErrorBoundaryProps } from "@pylonsync/react";
import { Button } from "@/components/ui/button";

export default function ErrorPage({ error, reset }: ErrorBoundaryProps) {
  return (
    <main className="flex min-h-dvh flex-col items-center justify-center gap-3 px-4 text-center">
      <h1 className="text-[22px] font-semibold tracking-[-0.02em]">Something went wrong</h1>
      <p className="max-w-[48ch] text-[14px] text-muted-foreground">{error.message}</p>
      <Button onClick={reset}>Try again</Button>
    </main>
  );
}
