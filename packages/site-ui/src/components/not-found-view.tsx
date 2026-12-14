"use client";

import { Link } from "@pylonsync/react";
import { MarketingShell } from "./marketing-shell";
import { PageHead, Section } from "./sheet";

// The 404 body, for both audiences at once.
//
// A person needs a way back. An agent needs to know which URLs DO exist —
// this same markup is what the runtime converts when a markdown request hits a
// missing page, so the list below is the recovery path in both
// representations. Keep it short and keep every link real.

const DESTINATIONS: { href: string; label: string; note: string; external?: boolean }[] = [
	{ href: "/", label: "Home", note: "What Pylon is, in one page" },
	{ href: "/product", label: "Product", note: "Every framework primitive" },
	{ href: "/developers", label: "Developers", note: "Docs, CLI, MCP server, API spec" },
	{
		href: "/developers/examples",
		label: "Templates",
		note: "Eighteen working starter apps",
	},
	{
		href: "https://docs.pylonsync.com",
		label: "Documentation",
		note: "Concepts, auth, plugins, operations",
		external: true,
	},
];

const MACHINE_READABLE: { href: string; label: string; note: string }[] = [
	{ href: "/llms.txt", label: "/llms.txt", note: "What Pylon is for, and where to find each resource" },
	{ href: "/sitemap.xml", label: "/sitemap.xml", note: "Every public page on this site" },
	{ href: "/openapi.json", label: "/openapi.json", note: "The agent API, described" },
	{ href: "/mcp.json", label: "/mcp.json", note: "The MCP server manifest" },
];

export function NotFoundView({ signedIn = false }: { signedIn?: boolean }) {
	return (
		<MarketingShell signedIn={signedIn}>
			<PageHead
				crumbs={[{ label: "404" }]}
				title="That page does not exist"
				lede="The URL is wrong, or the page moved. These pages exist."
			/>

			<Section id="pages" title="Pages">
				<div className="links one">
					{DESTINATIONS.map((d) =>
						d.external ? (
							<a key={d.href} className="row-link" href={d.href}>
								<strong>{d.label.toLowerCase()}</strong>
								<span className="arrow">↗</span>
								<span>{d.note}</span>
							</a>
						) : (
							<Link key={d.href} className="row-link" href={d.href}>
								<strong>{d.label.toLowerCase()}</strong>
								<span className="arrow">→</span>
								<span>{d.note}</span>
							</Link>
						),
					)}
				</div>
			</Section>

			<Section id="machine" title="Machine-readable">
				<div className="links one">
					{MACHINE_READABLE.map((d) => (
						<a key={d.href} className="row-link" href={d.href}>
							<strong>{d.label}</strong>
							<span className="arrow">→</span>
							<span>{d.note}</span>
						</a>
					))}
				</div>
				<p className="foot">
					<span>if a link on this site sent you here, tell us which link.</span>
					<Link href="/contact">contact us</Link>
				</p>
			</Section>
		</MarketingShell>
	);
}
