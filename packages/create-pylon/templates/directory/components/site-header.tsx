import { Link } from "@pylonsync/react";
import { WRAP } from "@/components/marketing";

const NAV_LINK = "text-sm text-muted-foreground transition-colors hover:text-foreground";

/**
 * The public nav: the brand, Browse, the submit link, and Sign in or
 * Dashboard.
 */
export function SiteHeader({
  brandName,
  submitLabel,
  signedIn,
}: {
  brandName: string;
  submitLabel: string;
  signedIn: boolean;
}) {
  return (
    <header className="border-b bg-background">
      <div className={`${WRAP} flex h-12 items-center justify-between gap-4`}>
        <Link href="/" className="truncate text-[15px] font-semibold">
          {brandName}
        </Link>
        <nav aria-label="Main" className="flex shrink-0 items-center gap-4 sm:gap-5">
          <a href="/#browse" className={NAV_LINK}>
            Browse
          </a>
          <Link href="/submit" className={NAV_LINK}>
            {submitLabel}
          </Link>
          <Link href={signedIn ? "/dashboard" : "/login"} className={NAV_LINK}>
            {signedIn ? "Dashboard" : "Sign in"}
          </Link>
        </nav>
      </div>
    </header>
  );
}
