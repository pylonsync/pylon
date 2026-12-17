"use client";

import { useEffect, useState } from "react";
import { cn } from "@/lib/utils";
import { zoneCity } from "@/lib/zoned-time";

/**
 * Names the business time zone when the visitor's browser is in another one.
 * The server does not know the browser's zone, so the note shows after load.
 */
export function ZoneNote({ timeZone, className }: { timeZone: string; className?: string }) {
  const [browserZone, setBrowserZone] = useState<string | null>(null);
  useEffect(() => {
    setBrowserZone(Intl.DateTimeFormat().resolvedOptions().timeZone);
  }, []);
  if (!browserZone || browserZone === timeZone) return null;
  return (
    <p className={cn("text-xs text-muted-foreground", className)}>
      All times are in {zoneCity(timeZone)} time ({timeZone}).
    </p>
  );
}
