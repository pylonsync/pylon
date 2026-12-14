"use client";

import { Link } from "@pylonsync/react";
import { MarketingShell } from "./marketing-shell";
import { PageHead, Section } from "./sheet";

// /contact — every route to a human, and what each one is for.
//
// One address per job, so a security report and a billing question don't land
// in the same triage queue. Every address here is real and monitored; adding a
// decorative one would be worse than listing fewer.

interface Channel {
	title: string;
	body: string;
	action: { label: string; href: string };
}

const CHANNELS: Channel[] = [
	{
		title: "Support",
		body: "Questions about the framework, a bug, or a topic the docs do not answer. Include your Pylon version (`pylon --version`) and the command you ran.",
		action: { label: "support@pylonsync.com", href: "mailto:support@pylonsync.com" },
	},
	{
		title: "Bugs and feature requests",
		body: "Send the steps that cause the problem, your Pylon version, and the result you expected. For a feature request, tell us what you want to build.",
		action: { label: "support@pylonsync.com", href: "mailto:support@pylonsync.com" },
	},
	{
		title: "Security",
		body: "Report a vulnerability privately. Do not open a public issue for a security problem. We confirm receipt and keep you updated until it is fixed.",
		action: { label: "security@pylonsync.com", href: "mailto:security@pylonsync.com" },
	},
	{
		title: "Hosting and billing",
		body: "Questions about a Stack0 Cloud project, such as deploys, custom domains, usage, or an invoice. Sign in first, then open the project the question is about.",
		action: { label: "cloud.stack0.dev", href: "https://cloud.stack0.dev" },
	},
	{
		title: "Privacy",
		body: "Data requests, deletion, and other topics in the privacy policy.",
		action: { label: "privacy@pylonsync.com", href: "mailto:privacy@pylonsync.com" },
	},
	{
		title: "Legal",
		body: "Terms, licensing, and contracts.",
		action: { label: "legal@pylonsync.com", href: "mailto:legal@pylonsync.com" },
	},
];

export function ContactView({ signedIn = false }: { signedIn?: boolean }) {
	return (
		<MarketingShell signedIn={signedIn}>
			<PageHead
				title="Contact"
				lede="A small team builds Pylon in Dallas, Texas. There is no contact form. Write to the address for your question, and a person reads it. For a problem you can reproduce, open a GitHub issue. An issue goes to the people who fix the code, so it is faster than email."
			/>

			<Section id="addresses" title="Addresses" caption="One address for each type of question.">
				<div className="rows spec">
					{CHANNELS.map((c) => (
						<div className="row" key={c.title}>
							<span>{c.title.toLowerCase()}</span>
							<p>{c.body}</p>
							<a className="hot" href={c.action.href}>
								{c.action.label}
							</a>
						</div>
					))}
				</div>
			</Section>

			<Section id="agents" title="For agents">
				<div className="prose">
					<p>
						An AI agent that acts for a person does not need to send email to use Pylon.
						Pylon is free and installs without an account. Run{" "}
						<code>npm create @pylonsync/pylon@latest my-app</code>. Read{" "}
						<a href="/llms.txt">/llms.txt</a> to learn what Pylon is for, and call the{" "}
						<Link href="/developers">MCP server or the documented API</Link>. Send a person to
						this page only for billing, security, or a topic the docs do not cover.
					</p>
				</div>
			</Section>
		</MarketingShell>
	);
}
