"use client";

import { MarketingShell } from "./marketing-shell";
import { InstallBar, Out, PageHead, Section, Tiles } from "./sheet";
import { PRODUCT_GROUPS } from "../lib/site-nav";
import { ctaUrl } from "../lib/account-urls";

// /product: every part of the framework, grouped as build, ship, and clients.
// The text comes from the same data as the detail pages, so the two agree.
export function ProductIndexView({ signedIn = false }: { signedIn?: boolean }) {
	return (
		<MarketingShell signedIn={signedIn} current="/product">
			<PageHead
				crumbs={[{ label: "product" }]}
				title="Product"
				lede="Database, sync, auth, functions, realtime, storage, search, jobs, and SSR are parts of one framework. Select a part to read more."
			>
				<div className="hero-links">
					<a className="primary" href={ctaUrl(signedIn)}>
						{signedIn ? "open the dashboard" : "create an account"}
						<span className="arrow">→</span>
					</a>
					<Out href="https://docs.pylonsync.com">docs</Out>
				</div>
			</PageHead>

			{PRODUCT_GROUPS.map((group) => (
				<Section
					key={group.title}
					id={group.title.toLowerCase()}
					title={group.title}
					caption={GROUP_CAPTIONS[group.title]}
				>
					<Tiles
						items={group.links.map((link) => ({
							icon: link.icon,
							title: link.label.toLowerCase(),
							text: link.desc,
							href: link.href,
						}))}
					/>
				</Section>
			))}

			<Section
				id="start"
				title="Start"
				caption="Make a full-stack Pylon app and run it on your computer."
			>
				<InstallBar
					methods={[
						{ id: "new", label: "", command: "npm create @pylonsync/pylon@latest" },
					]}
				/>
			</Section>
		</MarketingShell>
	);
}

const GROUP_CAPTIONS: Record<string, string> = {
	Build: "The parts of the runtime that you write your app with.",
	Ship: "Run the same runtime as a managed service.",
	Clients: "Connect from a platform other than the web.",
};
