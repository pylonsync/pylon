import { BrandMark } from "@/components/brand-mark";
import { BRAND } from "@/lib/brand";

/** The screen while the session or the team check is in progress. */
export function LoadingScreen() {
  return (
    <main className="flex min-h-dvh items-center justify-center" aria-busy="true">
      <BrandMark className="size-8 animate-pulse" />
      <span className="sr-only">Loading {BRAND.name}</span>
    </main>
  );
}
