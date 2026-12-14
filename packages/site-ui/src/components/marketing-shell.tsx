"use client";

import type { ReactNode } from "react";
import { Sheet } from "./sheet";

// Chrome for every page: the top bar, the content column, and the footer.
// `signedIn` comes from each route's server component so the top bar shows
// the right link in the first paint.
export function MarketingShell({
	signedIn = false,
	current,
	children,
}: {
	signedIn?: boolean;
	/** The top-bar path to mark as the current page. */
	current?: string;
	children: ReactNode;
}) {
	return (
		<Sheet signedIn={signedIn} current={current}>
			{children}
		</Sheet>
	);
}
