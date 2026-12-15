"use client";

import { Link } from "@pylonsync/react";
import { MarketingShell } from "./marketing-shell";
import { InstallBar, Out, PageHead, Section } from "./sheet";
import { getComparison, type Comparison } from "../lib/comparison-content";
import { ctaUrl } from "../lib/account-urls";

// A single /vs/<slug> comparison. The structured data (FAQPage +
// BreadcrumbList) renders inline so crawlers and AI engines see it in the SSR
// HTML.
export function ComparisonView({
	slug,
	signedIn = false,
}: {
	slug: string;
	signedIn?: boolean;
}) {
	const c = getComparison(slug);
	if (!c) {
		return (
			<MarketingShell signedIn={signedIn} current="/vs">
				<PageHead
					crumbs={[{ href: "/vs", label: "Compare" }, { label: "Not found" }]}
					title="Not found"
					lede="This comparison does not exist."
				>
					<div className="hero-links">
						<Link href="/vs" className="primary">
							all comparisons<span className="arrow">→</span>
						</Link>
					</div>
				</PageHead>
			</MarketingShell>
		);
	}

	return (
		<MarketingShell signedIn={signedIn} current="/vs">
			{/* JSON-LD structured data. Source is the static comparison map (no
			    user input); we still escape "<" → \u003c so a stray "</script>"
			    in any string can never break out of the script element. */}
			<script
				type="application/ld+json"
				dangerouslySetInnerHTML={{ __html: structuredDataJson(c) }}
			/>

			<PageHead
				crumbs={[{ href: "/vs", label: "Compare" }, { label: `vs. ${c.competitor}` }]}
				title={`Pylon vs. ${c.competitor}`}
				lede={c.lede}
			>
				<div className="hero-links">
					<a href={ctaUrl(signedIn)} className="primary">
						{signedIn ? "open the dashboard" : "create an account"}
						<span className="arrow">→</span>
					</a>
					<Out href={c.competitorUrl}>what is {c.competitor}?</Out>
				</div>
			</PageHead>

			<Section id="tldr" title="TL;DR">
				<ul className="ruled two">
					<li>
						<strong>choose {c.competitor} if…</strong>
						<span>{c.tldr.chooseCompetitor}</span>
					</li>
					<li>
						<strong className="hot">choose pylon if…</strong>
						<span>{c.tldr.choosePylon}</span>
					</li>
				</ul>
			</Section>

			<Section id="architecture" title="Architecture at a glance">
				<div className="rows compare">
					<div className="rows-head">
						<span />
						<span className="hot">pylon</span>
						<span>{c.competitor.toLowerCase()}</span>
					</div>
					{c.architecture.map((row) => (
						<div className="row" key={row.dim}>
							<span className="dim">{row.dim}</span>
							<span data-label="pylon">{row.pylon}</span>
							<span data-label={c.competitor.toLowerCase()} className="text-[var(--color-ink-3)]">
								{row.competitor}
							</span>
						</div>
					))}
				</div>
			</Section>

			<Section id="same-shape" title="What both ship">
				<ul className="ruled two">
					{c.sameShape.map((s) => (
						<li key={s}>{s}</li>
					))}
				</ul>
			</Section>

			<Section id="wins" title="Where each wins">
				<div className="steps">
					<div>
						<h3>where {c.competitor} wins</h3>
						<ul className="ruled">
							{c.competitorBetter.map((item) => (
								<li key={item.title}>
									<strong>{item.title}</strong>
									<span>{item.body}</span>
								</li>
							))}
						</ul>
					</div>
					<div>
						<h3 className="hot">where pylon wins</h3>
						<ul className="ruled">
							{c.pylonBetter.map((item) => (
								<li key={item.title}>
									<strong>{item.title}</strong>
									<span>{item.body}</span>
								</li>
							))}
						</ul>
					</div>
				</div>
			</Section>

			{c.migration && (
				<Section id="migration" title={`Moving from ${c.competitor}`}>
					<div className="rows pairs">
						<div className="rows-head">
							<span>{c.competitor.toLowerCase()}</span>
							<span className="hot">pylon</span>
						</div>
						{c.migration.map((row) => (
							<div className="row" key={row.competitor}>
								<code className="!text-[var(--color-ink-3)]">{row.competitor}</code>
								<code>{row.pylon}</code>
							</div>
						))}
					</div>
				</Section>
			)}

			<Section id="honest-take" title="Our view">
				<p>{c.honestWeakness}</p>
			</Section>

			<Section
				id="start"
				title="Try Pylon"
				caption="Create a full-stack app with one command. Deploy it on the Stack0 Cloud free tier."
			>
				<InstallBar
					methods={[{ id: "new", label: "", command: "npm create @pylonsync/pylon@latest" }]}
				/>
				<p className="foot">
					<Link href="/vs">see all comparisons</Link>
					<Out href={ctaUrl(signedIn)} className="hot">
						{signedIn ? "open the dashboard" : "create an account"}
					</Out>
				</p>
			</Section>
		</MarketingShell>
	);
}

// Serialize the JSON-LD graph, escaping "<" so a "</script>" sequence in any
// string can never terminate the <script> element early (XSS hardening, even
// though the source data is static and trusted).
function structuredDataJson(data: Comparison): string {
	return JSON.stringify(buildStructuredData(data)).replace(/</g, "\\u003c");
}

function buildStructuredData(data: Comparison) {
	const pageUrl = `https://www.pylonsync.com/vs/${data.slug}`;
	return {
		"@context": "https://schema.org",
		"@graph": [
			{
				"@type": "BreadcrumbList",
				itemListElement: [
					{
						"@type": "ListItem",
						position: 1,
						name: "Pylon",
						item: "https://www.pylonsync.com/",
					},
					{
						"@type": "ListItem",
						position: 2,
						name: "Compare",
						item: "https://www.pylonsync.com/vs",
					},
					{
						"@type": "ListItem",
						position: 3,
						name: `vs. ${data.competitor}`,
						item: pageUrl,
					},
				],
			},
			{
				"@type": "FAQPage",
				mainEntity: [
					{
						"@type": "Question",
						name: `When should I choose ${data.competitor}?`,
						acceptedAnswer: {
							"@type": "Answer",
							text: data.tldr.chooseCompetitor,
						},
					},
					{
						"@type": "Question",
						name: "When should I choose Pylon?",
						acceptedAnswer: {
							"@type": "Answer",
							text: data.tldr.choosePylon,
						},
					},
				],
			},
		],
	};
}
