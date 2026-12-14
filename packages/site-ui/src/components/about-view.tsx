"use client";

import { Link } from "@pylonsync/react";
import { MarketingShell } from "./marketing-shell";
import { Out, PageHead, Section } from "./sheet";

// /about — what Pylon is, who builds it, and how it is paid for.
//
// This page exists for people deciding whether to depend on us, and for the
// agents that answer them. So it says the checkable things: the license, where
// the client libraries are, what the hosted product is, and how to reach a
// human. No claims a reader cannot verify from the published packages.

const FACTS: { label: string; value: React.ReactNode }[] = [
	{ label: "What it is", value: "A full-stack web framework" },
	{ label: "License", value: "MIT, for the client libraries" },
	{
		label: "Client libraries",
		value: (
			<>
				<a href="https://www.npmjs.com/org/pylonsync">npm</a>,{" "}
				<a href="https://github.com/pylonsync/pylon-swift">Swift</a>,{" "}
				<a href="https://github.com/pylonsync/pylon-csharp">C#</a>
			</>
		),
	},
	{ label: "Runtime", value: "A Rust server that runs your TypeScript on Bun" },
	{ label: "Database", value: "SQLite by default, Postgres when you need it" },
	{ label: "Built in", value: "Dallas, Texas" },
];

export function AboutView({ signedIn = false }: { signedIn?: boolean }) {
	return (
		<MarketingShell signedIn={signedIn}>
			<PageHead title="About Pylon" />

			<Section id="story" title="What and why">
				<div className="prose">
					<p>
						Pylon is a full-stack framework for web applications, with live
						sync and a Rust core. The database, the transactions, and the sync engine are
						Rust. One binary contains the parts that a product usually gets from four or five
						services. These are a typed schema with automatic migrations,
						row-level access policies, server functions, live queries over
						WebSocket, authentication, and React server rendering. It runs on
						SQLite by default and on Postgres when a project needs more than
						one machine.
					</p>
					<p>
						Pylon is for coding agents and for people. An agent that writes an
						app must keep the full stack in context, and each extra service is
						one more place to connect the parts incorrectly. In Pylon, the
						schema, the access rules, the server code, and the frontend are in
						one project, in one language, and run with one command. Pylon
						includes an agent skill file, an MCP server, and machine-readable
						docs, so an agent can check its work.
					</p>
					<p>
						The framework is free to use and to self-host, and it needs no
						account. The client libraries have the MIT license. The TypeScript
						SDKs are on{" "}
						<a href="https://www.npmjs.com/org/pylonsync">npm</a>, and the{" "}
						<a href="https://github.com/pylonsync/pylon-swift">Swift SDK</a>{" "}
						and <a href="https://github.com/pylonsync/pylon-csharp">C# SDK</a>{" "}
						are on GitHub. The{" "}
						<a href="https://github.com/pylonsync/pylon-templates">
							starter templates
						</a>{" "}
						and{" "}
						<a href="https://github.com/pylonsync/pylon-examples">example apps</a>{" "}
						are on GitHub too.
					</p>
					<p>
						<a href="https://cloud.stack0.dev">Stack0 Cloud</a> pays for the
						work. It is managed hosting for Pylon apps. Stack0 Cloud runs the
						same binary that you run locally, deploys with one command, and
						charges by usage, with a free tier and no monthly minimum. No part
						of Pylon needs an account. The deploy targets for Fly, Docker,
						Compose, and a plain systemd unit are maintained in the same
						repository as the framework.
					</p>
					<p>
						Pylon is built in Dallas, Texas. It is early software, and new
						releases come out often. The{" "}
						<a href="https://github.com/pylonsync/pylon-releases/releases">
							changelog
						</a>{" "}
						is public. To ask for a change, send an email to{" "}
						<a href="mailto:support@pylonsync.com">support@pylonsync.com</a>.
						Before you use Pylon for important work, read the{" "}
						<a href="https://docs.pylonsync.com/introduction">docs</a>, run{" "}
						<code>
							npm create @pylonsync/pylon@latest
						</code>
						, and tell us what does not work for you.
					</p>
				</div>
			</Section>

			<Section id="facts" title="Facts">
				<dl className="rows pairs prose">
					{FACTS.map((f) => (
						<div className="row" key={f.label}>
							<dt className="dim">{f.label.toLowerCase()}</dt>
							<dd>{f.value}</dd>
						</div>
					))}
				</dl>
				<p className="foot">
					<Link href="/contact">contact us</Link>
					<Link href="/developers">developer resources</Link>
					<Out href="https://docs.pylonsync.com">documentation</Out>
				</p>
			</Section>
		</MarketingShell>
	);
}
