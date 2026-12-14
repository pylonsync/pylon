import type { ReactNode } from "react";
import { MarketingShell } from "./marketing-shell";
import { PageHead, Section } from "./sheet";

// Shared chrome for the /privacy and /terms pages. Each LegalSection is a page
// section: the heading on the left, the text on the right. Static content
// only, so it renders straight through SSR.
export function LegalPage({
	title,
	lastUpdated,
	intro,
	signedIn = false,
	children,
}: {
	title: string;
	lastUpdated: string;
	intro: string;
	signedIn?: boolean;
	children: ReactNode;
}) {
	return (
		<MarketingShell signedIn={signedIn}>
			<PageHead crumbs={[{ label: "Legal" }, { label: title }]} title={title} lede={intro}>
				<p className="lede-more">Last updated {lastUpdated}</p>
			</PageHead>
			{children}
		</MarketingShell>
	);
}

function slugOf(heading: string): string {
	return heading
		.toLowerCase()
		.replace(/[^a-z0-9]+/g, "-")
		.replace(/^-|-$/g, "");
}

export function LegalSection({ heading, children }: { heading: string; children: ReactNode }) {
	return (
		<Section id={slugOf(heading)} title={heading}>
			<div className="prose">{children}</div>
		</Section>
	);
}

// A bulleted list for the dense sections (data collected, acceptable use).
export function LegalList({ items }: { items: ReactNode[] }) {
	return (
		<ul>
			{items.map((item, i) => (
				// biome-ignore lint/suspicious/noArrayIndexKey: static list
				<li key={i}>{item}</li>
			))}
		</ul>
	);
}
