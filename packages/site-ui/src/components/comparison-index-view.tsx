"use client";

import { Link } from "@pylonsync/react";
import { MarketingShell } from "./marketing-shell";
import { InstallBar, Out, PageHead, Section } from "./sheet";
import { COMPARISONS } from "../lib/comparison-content";
import { ctaUrl } from "../lib/account-urls";

// /vs: one row per competitor comparison.
export function ComparisonIndexView({
	signedIn = false,
}: {
	signedIn?: boolean;
}) {
	return (
		<MarketingShell signedIn={signedIn} current="/vs">
			<PageHead
				crumbs={[{ label: "Compare" }]}
				title="How Pylon compares"
				lede="Side-by-side comparisons with the backends that do some of the same work as Pylon. Each page has a short summary, an architecture table, the strengths of each side, and a migration map."
			/>

			<Section id="comparisons" title="Comparisons">
				<div className="links one">
					{COMPARISONS.map((c) => (
						<Link key={c.slug} className="row-link" href={`/vs/${c.slug}`}>
							<strong>Pylon vs. {c.competitor}</strong>
							<span className="arrow">→</span>
							<span>{c.metaDescription}</span>
						</Link>
					))}
				</div>
			</Section>

			<Section id="start" title="Try it">
				<InstallBar
					methods={[{ id: "new", label: "", command: "npm create @pylonsync/pylon@latest" }]}
				/>
				<p className="foot">
					<Link href="/product">see the product</Link>
					<Out href={ctaUrl(signedIn)} className="hot">
						{signedIn ? "open the dashboard" : "create an account"}
					</Out>
				</p>
			</Section>
		</MarketingShell>
	);
}
