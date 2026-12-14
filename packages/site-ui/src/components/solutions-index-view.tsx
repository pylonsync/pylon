"use client";

import { Link } from "@pylonsync/react";
import { MarketingShell } from "./marketing-shell";
import { Out, PageHead, Section, Tiles } from "./sheet";
import { SOLUTIONS } from "../lib/site-nav";
import { ctaUrl } from "../lib/account-urls";

// /solutions: one row per use case.
export function SolutionsIndexView({ signedIn = false }: { signedIn?: boolean }) {
	return (
		<MarketingShell signedIn={signedIn} current="/solutions">
			<PageHead
				crumbs={[{ label: "Solutions" }]}
				title="Solutions"
				lede="Pages for local-first apps, realtime collaboration, AI apps, and mobile apps that run on Pylon."
			/>

			<Section
				id="use-cases"
				title="Use cases"
				caption="Each page shows the problem, how Pylon solves it, and the parts it uses."
			>
				<Tiles
					items={SOLUTIONS.map((sol) => ({
						icon: sol.icon,
						title: sol.label.toLowerCase(),
						text: sol.desc,
						href: sol.href,
						external: sol.external,
					}))}
				/>
				<p className="foot">
					<span>each page links to the product pages it uses.</span>
					<span className="flex flex-wrap gap-x-5">
						<Link href="/product">see the product</Link>
						<Out href={ctaUrl(signedIn)} className="hot">
							{signedIn ? "open the dashboard" : "create an account"}
						</Out>
					</span>
				</p>
			</Section>
		</MarketingShell>
	);
}
