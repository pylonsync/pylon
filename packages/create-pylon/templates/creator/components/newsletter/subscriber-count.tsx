"use client";

import { useEffect, useRef, useState } from "react";

/**
 * The live subscriber count under the form. A change counts up to the new
 * value.
 */
export function SubscriberCount({ value, label }: { value: number; label: string }) {
  const shown = useCountUp(value);
  return (
    <p className="text-[15px] text-ink-2" data-testid="live-count">
      <span className="text-ink tabular-nums">{shown.toLocaleString("en-US")}</span> {label}
    </p>
  );
}

function useCountUp(target: number): number {
  const [shown, setShown] = useState(target);
  const fromRef = useRef(target);
  const rafRef = useRef<number | null>(null);
  useEffect(() => {
    const from = fromRef.current;
    if (from === target) return;
    const start = performance.now();
    const duration = 600;
    const step = (now: number) => {
      const t = Math.min(1, (now - start) / duration);
      const eased = 1 - Math.pow(1 - t, 3);
      setShown(Math.round(from + (target - from) * eased));
      if (t < 1) rafRef.current = requestAnimationFrame(step);
      else fromRef.current = target;
    };
    rafRef.current = requestAnimationFrame(step);
    return () => {
      if (rafRef.current != null) cancelAnimationFrame(rafRef.current);
      fromRef.current = target;
    };
  }, [target]);
  return shown;
}
