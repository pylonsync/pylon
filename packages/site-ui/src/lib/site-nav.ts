// The marketing site's link lists. The footer and the index pages (/product,
// /solutions, /developers) read from this file, so they stay in step.

import {
	BookOpen,
	Bot,
	Boxes,
	Braces,
	Cloud,
	Database,
	FileCode2,
	HardDrive,
	History,
	LayoutDashboard,
	LayoutTemplate,
	Lock,
	Radio,
	RefreshCw,
	Search,
	Server,
	Smartphone,
	SquareTerminal,
	Users,
	Workflow,
	Zap,
	type LucideIcon,
} from "lucide-react";

export interface NavLink {
	label: string;
	href: string;
	/** One-line description shown on the index pages. */
	desc?: string;
	/** External (full URL) — rendered as a plain <a>, not a client <Link>. */
	external?: boolean;
	/** The icon on the index pages. */
	icon?: LucideIcon;
}

export interface NavGroup {
	title: string;
	links: NavLink[];
}

/** The framework primitives, hosting, and clients, as /product/* pages. */
export const PRODUCT_GROUPS: NavGroup[] = [
	{
		title: "Build",
		links: [
			{
				label: "Sync engine",
				href: "/product/sync",
				icon: RefreshCw,
				desc: "Live queries over WebSocket. Local-first, offline-ready.",
			},
			{
				label: "Database",
				href: "/product/database",
				icon: Database,
				desc: "Typed schema, migrations on save. SQLite or Postgres.",
			},
			{
				label: "Auth & policies",
				href: "/product/auth",
				icon: Lock,
				desc: "Magic-link, 25+ OAuth, OIDC. Row-level access rules.",
			},
			{
				label: "Server functions",
				href: "/product/functions",
				icon: Braces,
				desc: "Queries, mutations, actions in TypeScript. Filename is the RPC.",
			},
			{
				label: "Realtime",
				href: "/product/realtime",
				icon: Radio,
				desc: "Rooms, presence, and authoritative tick-based shards.",
			},
			{
				label: "Storage",
				href: "/product/storage",
				icon: HardDrive,
				desc: "Presigned uploads to local disk or any S3 bucket.",
			},
			{
				label: "Search",
				href: "/product/search",
				icon: Search,
				desc: "BM25 ranking and live facets in your database.",
			},
			{
				label: "Workflows & jobs",
				href: "/product/workflows",
				icon: Workflow,
				desc: "Durable workflows, background jobs, version-controlled cron.",
			},
			{
				label: "SSR",
				href: "/product/ssr",
				icon: Server,
				desc: "Native React server rendering, with <Link> and <Image>.",
			},
			{
				label: "Studio",
				href: "/product/studio",
				icon: LayoutDashboard,
				desc: "Browse tables, tail logs, run mutations at /studio.",
			},
		],
	},
	{
		title: "Ship",
		links: [
			{
				// Named for the capability, not the brand: the brand already has
				// its own entry in SOLUTIONS below, and two nav items both reading
				// "Stack0 Cloud" told the visitor nothing about the difference. This
				// one is the framework's hosting story; that one is the product.
				label: "Managed hosting",
				href: "/product/cloud",
				icon: Cloud,
				desc: "Push to GitHub to deploy. Scaling, regions, domains, SSO.",
			},
		],
	},
	{
		title: "Clients",
		links: [
			{
				label: "Swift SDK",
				href: "/product/swift",
				icon: Smartphone,
				desc: "The same sync engine in Swift, for iOS and Mac.",
			},
		],
	},
];

export const SOLUTIONS: NavLink[] = [
	{
		// Stack0 Cloud is a separate product on its own domain.
		label: "Stack0 Cloud",
		href: "https://cloud.stack0.dev",
		icon: Boxes,
		external: true,
		desc: "Purpose-built tools for a handful of users, with deployment, auth, data, and backups included.",
	},
	{
		label: "Local-first apps",
		href: "/solutions/local-first",
		icon: Zap,
		desc: "Instant, offline-capable apps that sync when they reconnect.",
	},
	{
		label: "Realtime collaboration",
		href: "/solutions/collaboration",
		icon: Users,
		desc: "Multiplayer docs, boards, and presence, built in.",
	},
	{
		label: "AI apps & agents",
		href: "/solutions/ai-apps",
		icon: Bot,
		desc: "ctx.llm and live state for streaming AI apps and agents.",
	},
	{
		label: "Mobile (Swift)",
		href: "/solutions/mobile",
		icon: Smartphone,
		desc: "Native iOS and Mac apps with the Swift SDK and the Loro bridge.",
	},
];

export const DEVELOPERS: NavLink[] = [
	{
		label: "Documentation",
		href: "https://docs.pylonsync.com",
		icon: BookOpen,
		desc: "Guides, the schema model, the policy DSL, the API reference.",
		external: true,
	},
	{
		label: "Examples",
		href: "/developers/examples",
		icon: LayoutTemplate,
		desc: "Production-shaped apps: chat, marketplace, multiplayer, more.",
	},
	{
		label: "Claude skill",
		href: "/skill",
		icon: FileCode2,
		desc: "One file that teaches Claude Code to write Pylon that compiles.",
	},
	{
		label: "Developer resources",
		href: "/developers",
		icon: SquareTerminal,
		desc: "Docs, the CLI, templates, the MCP server, and the agent API spec.",
	},
	{
		label: "Changelog",
		href: "https://github.com/pylonsync/pylon-releases/releases",
		icon: History,
		desc: "What shipped, release by release.",
		external: true,
	},
];

/** Competitor comparisons (/vs/*). slug → display name. */
export const COMPARISONS: NavLink[] = [
	{ label: "Pylon vs Supabase", href: "/vs/supabase" },
	{ label: "Pylon vs Convex", href: "/vs/convex" },
	{ label: "Pylon vs Firebase", href: "/vs/firebase" },
	{ label: "Pylon vs InstantDB", href: "/vs/instantdb" },
	{ label: "All comparisons", href: "/vs" },
];
