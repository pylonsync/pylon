import { Link } from "@pylonsync/react";
import { MarketingShell } from "./marketing-shell";
import { PageHead } from "./sheet";

// Rendered in place of the /vs comparison pages while they're hidden
// pre-launch (COMPARISONS_ENABLED === false in lib/comparison-content.ts). The
// routes also set a 404 status and noindex these URLs so they drop out of
// search; this body keeps the site chrome for anyone who follows a stale link.
export function ComparisonHidden({ signedIn = false }: { signedIn?: boolean }) {
	return (
		<MarketingShell signedIn={signedIn}>
			<PageHead title="Page not found" lede="This page is not available.">
				<div className="hero-links">
					<Link href="/product" className="primary">
						see the product<span className="arrow">→</span>
					</Link>
				</div>
			</PageHead>
		</MarketingShell>
	);
}
