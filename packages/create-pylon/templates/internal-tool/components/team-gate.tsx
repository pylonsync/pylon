import { LogOut, RotateCw } from "lucide-react";
import { Button } from "@/components/ui/button";
import { BrandMark } from "@/components/brand-mark";
import { BRAND } from "@/lib/brand";

/**
 * The screen for a signed-in account that is not on the team, or when the
 * team check failed. It shows no team data: the server sends none.
 */
export function TeamGate({
  email,
  error,
  onRetry,
  onSignOut,
}: {
  /** The signed-in email, when the check said "not on the team". */
  email: string | null;
  /** The reason the check failed, when it did. */
  error: string | null;
  onRetry: () => void;
  onSignOut: () => void;
}) {
  return (
    <main className="flex min-h-dvh items-center justify-center bg-surface-1 px-4 py-10">
      <div className="w-full max-w-[380px] rounded-xl border border-border bg-background p-6 shadow-[0_1px_2px_rgb(0_0_0/0.04),0_12px_32px_-12px_rgb(0_0_0/0.12)] sm:p-7">
        <BrandMark className="size-8 rounded-[9px]" />
        <h1 className="mt-5 text-[18px] font-semibold tracking-[-0.015em]">
          {error ? `${BRAND.name} did not load` : "You are not on this team"}
        </h1>
        <p className="mt-1.5 text-[13px] leading-5 text-muted-foreground [overflow-wrap:anywhere]">
          {error ? (
            error
          ) : (
            <>
              Ask an admin to invite <span className="font-medium text-foreground">{email}</span>.
              Then select Check again.
            </>
          )}
        </p>
        <div className="mt-6 flex flex-wrap gap-2">
          <Button onClick={onRetry}>
            <RotateCw />
            Check again
          </Button>
          <Button variant="outline" onClick={onSignOut}>
            <LogOut />
            Sign out
          </Button>
        </div>
      </div>
    </main>
  );
}
