"use client";

import { useEffect, useRef, useState } from "react";
import { stockStatus } from "@/lib/shop";
import { cn } from "@/lib/utils";

/**
 * Stock status with a colored dot. When the live count changes, the line
 * flashes once so the change is visible.
 */
export function StockLine({ stock }: { stock: number }) {
  const status = stockStatus(stock);
  const flash = useChangeCount(stock);
  const dot = status.kind === "sold_out" ? "bg-ink/25" : status.kind === "low" ? "bg-brand" : "bg-[#5d7a4a]";
  return (
    <p
      key={flash}
      aria-live="polite"
      className={cn(
        "-mx-1 flex items-center gap-2 rounded-full px-1 text-[13px] tabular-nums",
        flash > 0 && "stock-tick",
        status.kind === "low" ? "font-medium text-ink" : "text-ink-2",
      )}
    >
      <span className="relative flex size-1.5">
        {status.kind === "low" ? <span className={cn("ping-soft absolute inset-0 rounded-full", dot)} /> : null}
        <span className={cn("relative size-1.5 rounded-full", dot)} />
      </span>
      {status.label}
    </p>
  );
}

// Counts how many times `value` has changed since mount (0 on first render).
function useChangeCount(value: number) {
  const prev = useRef(value);
  const [count, setCount] = useState(0);
  useEffect(() => {
    if (prev.current !== value) {
      prev.current = value;
      setCount((c) => c + 1);
    }
  }, [value]);
  return count;
}
