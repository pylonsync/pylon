"use client";

import { Link } from "@pylonsync/react";
import { MarketingShell } from "./marketing-shell";
import { InstallBar, PageHead, Section } from "./sheet";

// /developers — one page that names every developer and agent resource Pylon
// publishes, at the URL it lives at.
//
// Each resource is listed by its name ("Pylon CLI", "Pylon MCP server", "Pylon
// OpenAPI spec", "Pylon agent skill") next to its link, so a search for the
// name finds this page.

interface Resource {
	name: string;
	href: string;
	external?: boolean;
	what: string;
	/** A note on how to use it. */
	how?: string;
	/** Commands to run. */
	cmds?: string[];
}

const BUILD: Resource[] = [
	{
		name: "Pylon documentation",
		href: "https://docs.pylonsync.com",
		external: true,
		what: "Every concept, from entities and policies to auth, plugins, clients, and operations.",
		how: "Add .md to any page URL to read it as markdown.",
	},
	{
		name: "Pylon CLI",
		href: "https://www.npmjs.com/package/@pylonsync/cli",
		external: true,
		what: "The official command line tool: dev, build, test, verify, deploy, logs, secrets, domains, and database backups.",
		how: "Use npm create for a new app, or the install script for the global binary. Every command takes --json.",
		cmds: [
			"npm create @pylonsync/pylon@latest my-app",
			"curl -fsSL https://www.pylonsync.com/install.sh | bash",
		],
	},
	{
		name: "Starter templates",
		href: "/developers/examples",
		what: "Eighteen working apps: SaaS, chat, shop, marketplace, directory, CRM, helpdesk, AI chat, and more.",
		cmds: ["npm create @pylonsync/pylon@latest my-app -- --template saas"],
	},
	{
		name: "Swift SDK",
		href: "https://github.com/pylonsync/pylon-swift",
		external: true,
		what: "The client for iOS and macOS apps. Add it with Swift Package Manager. MIT licensed.",
	},
	{
		name: "C# SDK",
		href: "https://github.com/pylonsync/pylon-csharp",
		external: true,
		what: "The client for Unity and .NET apps. Add it with the Unity Package Manager. MIT licensed.",
	},
	{
		name: "Template source",
		href: "https://github.com/pylonsync/pylon-templates",
		external: true,
		what: "The source of every starter template. MIT licensed.",
	},
	{
		name: "Changelog",
		href: "https://github.com/pylonsync/pylon-releases/releases",
		external: true,
		what: "What shipped, release by release.",
	},
];

const AGENTS: Resource[] = [
	{
		name: "Pylon agent skill",
		href: "/skill",
		what: "One markdown file that teaches a coding agent to write Pylon that compiles: the schema DSL, the policy language, the function types, the hooks, and the common mistakes.",
		how: "Read it at /pylon-skill.md, or load it into Claude Code as a skill.",
	},
	{
		name: "llms.txt",
		href: "/llms.txt",
		what: "What Pylon is for, when to use it, and where to find the other resources. The file uses the llmstxt.org format.",
	},
	{
		name: "Pylon MCP server",
		href: "/mcp.json",
		what: "A remote Model Context Protocol server over Streamable HTTP. Four read-only tools: search the docs, read a page, list templates, fetch the skill. No account, no key.",
		cmds: ["claude mcp add --transport http pylon https://www.pylonsync.com/mcp"],
	},
	{
		name: "Pylon agent API (OpenAPI 3.1)",
		href: "/openapi.json",
		what: "The same four operations as plain HTTP GETs under /agent/v1, with unique operation ids, typed parameters, and response schemas for function calling.",
		cmds: ["curl 'https://www.pylonsync.com/agent/v1/docs/search?q=policies'"],
	},
	{
		name: "Markdown pages",
		href: "/index.md",
		what: "Every page on this site is also readable as markdown, with no navigation or scripts around it.",
		how: "Add .md to any path, or send Accept: text/markdown.",
	},
];

function ResourceRows({ items }: { items: Resource[] }) {
	return (
		<div className="rows spec">
			{items.map((r) => {
				const plain =
					r.external ||
					r.href.endsWith(".txt") ||
					r.href.endsWith(".json") ||
					r.href.endsWith(".md");
				return (
					<div className="row" key={r.name}>
						{plain ? (
							<a href={r.href}>
								{r.name.toLowerCase()}
								{r.external ? <span className="arrow">↗</span> : null}
							</a>
						) : (
							<Link href={r.href}>{r.name.toLowerCase()}</Link>
						)}
						<p>{r.what}</p>
						{r.how ? <span className="dim">{r.how}</span> : null}
						{r.cmds?.map((c) => (
							<code key={c}>{c}</code>
						))}
					</div>
				);
			})}
		</div>
	);
}

export function DevelopersView({ signedIn = false }: { signedIn?: boolean }) {
	return (
		<MarketingShell signedIn={signedIn} current="/developers">
			<PageHead
				title="Developer resources"
				lede="Everything Pylon publishes for people who write code, and for the agents that write it with them. All of it is public and free, and you do not need an account."
			/>

			<Section
				id="build"
				title="Build with Pylon"
				caption="Docs, the CLI, the templates, and the client SDKs."
			>
				<ResourceRows items={BUILD} />
			</Section>

			<Section
				id="agents"
				title="For agents"
				caption="Agents can read this site directly. These resources need no key, no signup, and no rate-limit exemption."
			>
				<ResourceRows items={AGENTS} />
			</Section>

			<Section
				id="connect"
				title="Connect an agent"
				caption="Point Claude Code, or any MCP client, at the hosted server. It has four read-only tools and needs no credentials."
			>
				<InstallBar
					methods={[
						{
							id: "mcp",
							label: "",
							command: "claude mcp add --transport http pylon https://www.pylonsync.com/mcp",
						},
					]}
				/>
			</Section>
		</MarketingShell>
	);
}
