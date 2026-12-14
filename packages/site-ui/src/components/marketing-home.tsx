"use client";

import { Link } from "@pylonsync/react";
import { useEffect, useState } from "react";
import {
	Activity,
	Braces,
	Clock3,
	Cloud,
	Copy,
	Database,
	FileText,
	GitPullRequest,
	Github,
	Globe2,
	HardDrive,
	KeyRound,
	LayoutDashboard,
	Lock,
	MoonStar,
	PackageCheck,
	Radio,
	RefreshCw,
	Search,
	Server,
	ShieldCheck,
	SquareTerminal,
	Table2,
	Upload,
	Workflow,
	Boxes,
	Unplug,
	Code2,
	Network,
	type LucideIcon,
} from "lucide-react";
import { PylonMark } from "./brand";
import { CodePanel } from "./code-panel";
import { Logo, type LogoId } from "./logos";
import { CopyButton, InstallBar, Out, Section, Sheet, type Tile, Tiles } from "./sheet";
import { SyncDemo } from "./sync-demo";
import { createCommand, featuredExamples, templateRepoUrl } from "../lib/examples-content";
import { ctaUrl } from "../lib/account-urls";

const DOCS = "https://docs.pylonsync.com";
const REPO = "https://github.com/pylonsync/pylon";

// Check every command and URL here against the skill served at /pylon-skill.md
// and against skill-view.tsx before you edit. When they differ, an agent
// follows a dead link.
const SCAFFOLD = "npm create @pylonsync/pylon@latest";
const SKILL = "npx -y skills add pylonsync/pylon-skills -y -a claude-code -a codex -a cursor";

const AGENT_BRIEF = `Build an app with Pylon (pylonsync.com), a full-stack framework with live
sync and a Rust core: schema, row-level policies, auth, server functions,
live queries, storage, search, jobs, and server-rendered React on one port.

Load the skill first:
  ${SKILL}

References:
  Docs index (agent-readable)  https://docs.pylonsync.com/llms.txt
  Raw skill file               https://www.pylonsync.com/pylon-skill.md
  Example apps                 https://github.com/pylonsync/pylon-examples

Scaffold:
  npm create @pylonsync/pylon@latest my-app
  # add -- --template saas | chat | shop | directory | crm | ai-chat (18 total)

Requires Bun >= 1.0 on PATH. Linux: x86_64, glibc 2.28 or newer.

Then build: `;

const WORKS_WITH: { group: string; logos: LogoId[] }[] = [
	{ group: "clients", logos: ["react", "typescript", "swift", "unity", "dotnet"] },
	{ group: "runtime", logos: ["rust", "bun", "sqlite", "postgresql"] },
	{ group: "coding agents", logos: ["claude", "openai", "cursor"] },
	{ group: "deploy", logos: ["stack0", "docker", "linux", "apple"] },
];

const INCLUDED: { icon: LucideIcon; label: string }[] = [
	{ icon: Database, label: "database" },
	{ icon: KeyRound, label: "auth" },
	{ icon: ShieldCheck, label: "access rules" },
	{ icon: Braces, label: "server functions" },
	{ icon: RefreshCw, label: "live queries" },
	{ icon: Upload, label: "file storage" },
	{ icon: Search, label: "search" },
	{ icon: Clock3, label: "background jobs" },
	{ icon: Server, label: "react ssr" },
];

const WHY: Tile[] = [
	{
		icon: Boxes,
		title: "one service, not six",
		text: "The database, auth, functions, realtime, file storage, and jobs run in one process.",
	},
	{
		icon: RefreshCw,
		title: "no sync code",
		text: "Writes show at once, wait offline, and roll back when a rule rejects them.",
	},
	{
		icon: ShieldCheck,
		title: "rules on every row",
		text: "The server checks every read and write. A table with no rule is closed.",
	},
	{
		icon: Unplug,
		title: "no lock-in",
		text: "The data is a SQLite file or a Postgres database. Run it where you want.",
	},
];

// The services a team usually connects to get what Pylon includes.
const WITHOUT: { icon: LucideIcon; label: string }[] = [
	{ icon: Database, label: "database host" },
	{ icon: KeyRound, label: "auth provider" },
	{ icon: Network, label: "realtime service" },
	{ icon: Braces, label: "function host" },
	{ icon: Upload, label: "file bucket" },
	{ icon: Clock3, label: "job queue" },
	{ icon: Code2, label: "sync and cache code" },
];

const FEATURES: Tile[] = [
	{ icon: RefreshCw, title: "live queries", text: "The server sends only the rows that changed.", href: "/product/sync" },
	{ icon: Table2, title: "typed schema", text: "Tables, migrations, and client types from one file.", href: "/product/database" },
	{ icon: ShieldCheck, title: "row-level policies", text: "Every read and write goes through your rules.", href: "/product/auth" },
	{ icon: KeyRound, title: "auth", text: "Email links, 25+ OAuth providers, OIDC, and API keys.", href: "/product/auth" },
	{ icon: Braces, title: "server functions", text: "Typed queries, mutations, and actions.", href: "/product/functions" },
	{ icon: Server, title: "server rendering", text: "React pages stream from the same server.", href: "/product/ssr" },
	{ icon: Radio, title: "rooms and presence", text: "Cursors and who is online, kept out of your tables.", href: "/product/realtime" },
	{ icon: Search, title: "faceted search", text: "Ranked full-text search with live facet counts.", href: "/product/search" },
	{ icon: Upload, title: "file uploads", text: "Signed uploads to local disk or an S3 bucket.", href: "/product/storage" },
	{ icon: Clock3, title: "background jobs", text: "runAfter, runAt, and cron in the same process.", href: "/product/workflows" },
	{ icon: Workflow, title: "workflows", text: "Saved steps that continue after a crash.", href: "/product/workflows" },
	{ icon: LayoutDashboard, title: "studio", text: "Tables, live queries, and logs at /studio.", href: "/product/studio" },
];

const AGENT_TOOLS: Tile[] = [
	{ icon: FileText, title: "AGENTS.md", text: "Rules the agent reads before it edits code.", href: "/skill" },
	{ icon: SquareTerminal, title: "one CLI", text: "Create, run, and deploy from one terminal.", href: "/developers" },
	{ icon: Braces, title: "typed clients", text: "Schema drift is a compile error.", href: "/product/functions" },
	{ icon: Activity, title: "visible state", text: "Tables, queries, and logs in /studio.", href: "/product/studio" },
];

const DEPLOY_STEPS: Tile[] = [
	{ icon: Github, title: "connect the repo", text: "Install the GitHub App, or run the CLI." },
	{ icon: GitPullRequest, title: "open a preview", text: "Each pull request gets an environment." },
	{ icon: PackageCheck, title: "build the release", text: "The schema applies before the switch." },
	{ icon: Globe2, title: "send traffic", text: "Production runs the same binary." },
];

const CLOUD: Tile[] = [
	{ icon: Globe2, title: "edge network", text: "Cloudflare caching, TLS, and DDoS protection." },
	{ icon: HardDrive, title: "resize on demand", text: "Up to 64 GB of RAM and 500 GB of storage." },
	{ icon: Copy, title: "replicas", text: "Up to 32 load-balanced replicas per region." },
	{ icon: Cloud, title: "regions", text: "US, EU, APAC, and South America." },
	{ icon: Database, title: "managed postgres", text: "In private beta. SQLite is the default." },
	{ icon: MoonStar, title: "stop when idle", text: "Scale to zero, or keep a project on." },
	{ icon: Globe2, title: "custom domains", text: "Bring your domain. TLS is automatic." },
	{ icon: Lock, title: "sso", text: "OIDC or SAML for your organization." },
	{ icon: Activity, title: "audit log", text: "An activity log and one-step volume restore." },
];

const APP_MODEL = `// one entity: a synced table and a typed client
const Order = entity("Order", {
  customer: field.string(),
  total: field.float(),
  paid: field.boolean().default(false),
});

// the access rule sits next to the schema. no rule means denied.
policy({ entity: "Order",
  allowRead: "auth.userId != null",
  allowInsert: "auth.userId == data.ownerId",
});

// the React side: live and typed, with no fetch
const { data } = db.useQuery("Order");`;

const RELEASE_LOG = `$ git push origin main
or
$ pylon deploy --target cloud
✓ build complete in 12s
✓ schema applied
✓ traffic moved with 0 errors
→ https://your-app.stack0.app`;

const QUESTIONS: [string, string][] = [
	[
		"Which database does it use?",
		"SQLite is the default. It uses one file and needs no setup. Set DATABASE_URL to a Postgres connection string to use the same schema and application code with Postgres. On Cloud, bundled SQLite is the default. Managed Postgres is in private beta.",
	],
	[
		"Do I have to use Stack0 Cloud?",
		"No. The runtime is one binary, and its source is public. Run it on your own computer or container platform with a volume for SQLite, or use your own Postgres database. Cloud runs the same binary.",
	],
	[
		"How do migrations work?",
		"Your schema is TypeScript. In development Pylon compares it to the database and applies the change when you save. On deploy the schema is applied as part of the release, before traffic moves.",
	],
	[
		"How do I deploy?",
		"Install the GitHub App and each push to your default branch deploys. Pull requests get preview environments. Or run pylon deploy from your computer or from CI.",
	],
	[
		"Which clients can connect?",
		"A typed React client with server rendering, and a Swift SDK for iOS and macOS. Each entity also gets a REST and realtime API, so any HTTP or WebSocket client can read and write under the same policies.",
	],
	[
		"What does auth include?",
		"Email links, 25+ OAuth providers, OIDC discovery, guest sessions, and API keys. Policies read the same auth.userId for every sign-in method, so the rules do not change per provider.",
	],
	[
		"Can it run background work?",
		"Yes. ctx.scheduler.runAfter, runAt, and cancel schedule follow-up work. Delays and retries run in the same process as your app. You do not deploy a separate queue or worker.",
	],
	[
		"What happens to my data if I leave?",
		"It is a SQLite file or an ordinary Postgres database. Make a dump and open it in any client. If you leave, you rewrite the SDK calls. The data stays as it is.",
	],
];

const FEATURED = featuredExamples();

// The SSR `session.exists` bit sets the first paint. The effect checks again
// after a client-side navigation back to this page.
function useSignedIn(initial: boolean): boolean {
	const [signedIn, setSignedIn] = useState<boolean>(initial);
	useEffect(() => {
		let cancelled = false;
		fetch("/api/auth/session", { credentials: "include" })
			.then((res) => res.json())
			.then((body) => {
				if (cancelled) return;
				const userId = body?.user?.id ?? body?.session?.user_id ?? null;
				setSignedIn(typeof userId === "string" && userId.length > 0);
			})
			.catch(() => {
				/* keep the SSR value */
			});
		return () => {
			cancelled = true;
		};
	}, []);
	return signedIn;
}

export function MarketingPage({ initialSignedIn = false }: { initialSignedIn?: boolean }) {
	const signedIn = useSignedIn(initialSignedIn);

	return (
		<Sheet signedIn={signedIn}>
			<section className="hero" aria-labelledby="headline">
				<div>
					<h1 id="headline" className="wordmark">
						<PylonMark aria-hidden="true" />
						Pylon
						<span className="sr-only">: a full-stack framework with live sync and a Rust core</span>
					</h1>
					<p className="lede">
						A <span className="mark">full-stack</span> framework with{" "}
						<span className="mark">live sync</span> and a <span className="mark">rust core</span>.
						Write the schema, the rules, and the server functions in TypeScript. Every client stays
						in sync.
					</p>
					<ul className="included" aria-label="Built in">
						{INCLUDED.map(({ icon: Icon, label }) => (
							<li key={label}>
								<Icon size={15} strokeWidth={1.7} aria-hidden="true" />
								{label}
							</li>
						))}
					</ul>
					<p className="lede-more">
						One <b>Rust</b> binary runs all of it on one port. <b>SQLite</b> by default,{" "}
						<b>Postgres</b> when you need it. Deploy to <b>Stack0 Cloud</b> or to your own server.
					</p>
					<div className="hero-links">
						<a href="#start" className="primary">get started<span className="arrow">↓</span></a>
						<Link href="/product/sync">how sync works</Link>
						<Out href={DOCS}>docs</Out>
						<Out href={REPO}>github</Out>
					</div>
					<InstallBar
						methods={[
							{ id: "new", label: "new app", command: SCAFFOLD },
							{ id: "template", label: "from a template", command: createCommand("saas") },
							{ id: "skill", label: "agent skill", command: SKILL },
						]}
					/>
					<details className="disclosure mt-6">
						<summary>brief for your agent</summary>
						<figure className="screen">
							<figcaption className="screen-head">
								<span>paste into claude code, codex, or cursor</span>
								<CopyButton text={AGENT_BRIEF} />
							</figcaption>
							<pre className="max-h-[260px] overflow-auto text-[12.5px] text-[var(--color-ink-2)]">
								{AGENT_BRIEF}
							</pre>
						</figure>
					</details>
				</div>
			</section>

			<Section id="live" title="Live sync" caption="Add an order in one app. It appears in the other app.">
				<SyncDemo />
			</Section>

			<Section id="why" title="Why Pylon" caption="Fewer services to run. Less sync code to write.">
				<div className="why-compare">
					<div className="why-side">
						<span className="why-label">without pylon</span>
						<ul className="why-stack">
							{WITHOUT.map(({ icon: Icon, label }) => (
								<li key={label}>
									<Icon size={14} strokeWidth={1.7} aria-hidden="true" />
									{label}
								</li>
							))}
						</ul>
					</div>
					<span className="why-arrow" aria-hidden="true">
						→
					</span>
					<div className="why-side">
						<span className="why-label">with pylon</span>
						<div className="why-one">
							<PylonMark size={30} aria-hidden="true" />
							<div>
								<strong>one binary</strong>
								<code>$ pylon dev</code>
							</div>
						</div>
					</div>
				</div>
				<Tiles items={WHY} cols={4} />
			</Section>

			<Section id="works-with" title="Works with" caption="Clients, runtimes, coding agents, and deploy targets.">
				<div className="logo-groups">
					{WORKS_WITH.map((g) => (
						<div key={g.group}>
							<span>{g.group}</span>
							<ul className="logos">
								{g.logos.map((id) => (
									<li key={id}>
										<Logo id={id} size={22} />
										<span aria-hidden="true">{LABELS[id]}</span>
									</li>
								))}
							</ul>
						</div>
					))}
				</div>
			</Section>

			<Section id="features" title="In the box" caption="One binary. No extra services.">
				<Tiles items={FEATURES} />
			</Section>

			<Section id="model" title="One file" caption="An entity, its rule, and a live query.">
				<CodePanel filename="app.ts" code={APP_MODEL} />
			</Section>

			<Section id="agents" title="For agents" caption="Built for Claude Code, Codex, and Cursor.">
				<Tiles items={AGENT_TOOLS} cols={4} />
			</Section>

			<Section id="templates" title="Templates" caption="Start from a working app.">
				<InstallBar
					methods={FEATURED.flatMap((ex) =>
						ex.template
							? [{ id: ex.template, label: ex.template, command: createCommand(ex.template) }]
							: [],
					)}
				/>
				<p className="foot">
					<span>
						{FEATURED.map((ex, i) =>
							ex.template ? (
								<span key={ex.template}>
									{i > 0 ? " · " : ""}
									<a href={templateRepoUrl(ex.template)}>{ex.name.toLowerCase()}</a>
								</span>
							) : null,
						)}
					</span>
					<Link href="/developers/examples">all templates</Link>
				</p>
			</Section>

			<Section id="deploy" title="Deploy" caption="Deploy to Stack0 Cloud from GitHub or the CLI, or run the binary on your own server.">
				<Tiles items={DEPLOY_STEPS} cols={4} />
				<CodePanel
					filename="my-app / release"
					code={RELEASE_LOG}
					shell
					status={<span className="text-[var(--color-ok)]">ready</span>}
				/>
			</Section>

			<Section id="cloud" title="Stack0 Cloud" caption="Managed hosting for the same binary.">
				<Tiles items={CLOUD} />
				<p className="foot">
					<a href={ctaUrl(signedIn)} className="hot">
						{signedIn ? "open the dashboard" : "create an account"}
						<span className="arrow">→</span>
					</a>
					<Out href={`${DOCS}/cloud`}>cloud docs</Out>
				</p>
			</Section>

			<Section id="faq" title="Questions">
				<div className="faq">
					{QUESTIONS.map(([q, a]) => (
						<details className="disclosure" key={q}>
							<summary>{q}</summary>
							<p>{a}</p>
						</details>
					))}
				</div>
			</Section>

			<Section id="start" title="Start" caption="Four commands.">
				<div className="steps">
					<div>
						<h3>
							<span className="n">01</span>create the app
						</h3>
						<InstallBar methods={[{ id: "new", label: "", command: `${SCAFFOLD} my-app` }]} />
						<h3>
							<span className="n">02</span>run it
						</h3>
						<CodePanel filename="terminal" shell code={"$ cd my-app\n$ pylon dev"} />
					</div>
					<div>
						<h3>
							<span className="n">03</span>connect your agent
						</h3>
						<InstallBar methods={[{ id: "skill", label: "", command: SKILL }]} />
						<h3>
							<span className="n">04</span>deploy
						</h3>
						<CodePanel filename="terminal" shell code={"$ pylon deploy"} />
					</div>
				</div>
			</Section>
		</Sheet>
	);
}

const LABELS: Record<LogoId, string> = {
	react: "React",
	typescript: "TypeScript",
	bun: "Bun",
	rust: "Rust",
	sqlite: "SQLite",
	postgresql: "Postgres",
	swift: "Swift",
	unity: "Unity",
	dotnet: ".NET",
	claude: "Claude Code",
	openai: "Codex",
	cursor: "Cursor",
	github: "GitHub",
	cloudflare: "Cloudflare",
	stack0: "Stack0 Cloud",
	docker: "Docker",
	linux: "Linux",
	apple: "macOS",
};
