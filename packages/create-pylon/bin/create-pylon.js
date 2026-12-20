#!/usr/bin/env node
/**
 * @pylonsync/create-pylon — scaffold a new Pylon app.
 *
 * Run via `npm create @pylonsync/pylon@latest [name]` (or
 * yarn/pnpm/bun create @pylonsync/pylon).
 *
 * Picks a template (barebones by default, saas to build a product, todo, …).
 * Most templates are one full-stack app. `mobile` and `consumer --platforms
 * ios,expo` are a monorepo: native apps that share a Pylon backend under
 * apps/api, so `bun run dev` brings the whole project up.
 *
 * Templates live as real files under ../templates/<scope>/<template>.
 * The scaffolder walks each requested template dir, substitutes
 * placeholders, and writes the result. Keeping them on disk (instead
 * of as inline strings in this file) is what stopped 0.3.50's tab-
 * mangling regression class — there is no JS template-literal layer
 * to corrupt.
 *
 * Node-runnable, no Bun required. Uses only Node-builtin APIs (no
 * runtime deps): npm/yarn/pnpm/bun's `create` runners just need a
 * working node binary.
 */

import {
	copyFileSync,
	cpSync,
	existsSync,
	lstatSync,
	mkdirSync,
	readFileSync,
	readdirSync,
	readlinkSync,
	statSync,
	symlinkSync,
	writeFileSync,
	renameSync,
} from "node:fs";
import { execFileSync } from "node:child_process";
import { homedir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { createInterface } from "node:readline/promises";
import { stdin, stdout, exit, argv, cwd } from "node:process";

// ---------------------------------------------------------------------------
// Locate templates relative to this script (works whether installed via
// npm, run from a clone, or invoked through `npx -p @pylonsync/create-pylon`).
// ---------------------------------------------------------------------------

const HERE = dirname(fileURLToPath(import.meta.url));
// PYLON_CREATE_TEMPLATES_DIR overrides the template source dir. Only used by
// the scaffolder's own tests (to point at a fixture / empty dir and exercise
// the missing-template guard); undocumented + irrelevant in normal use.
const TEMPLATES = process.env.PYLON_CREATE_TEMPLATES_DIR
	? resolve(process.env.PYLON_CREATE_TEMPLATES_DIR)
	: resolve(HERE, "..", "templates");

// ---------------------------------------------------------------------------
// Version pin — every generated dep references this version of @pylonsync/*.
// Read from this package's own package.json so the value follows the rest
// of the workspace automatically (release.sh bumps every package.json in
// lockstep). Hard-coding it here was a drift bug we hit historically.
// ---------------------------------------------------------------------------

const PYLON_VERSION = JSON.parse(
	readFileSync(resolve(HERE, "..", "package.json"), "utf8"),
).version;

// ---------------------------------------------------------------------------
// Templates + platforms registry
//
// Each template declares which platforms it supports. Unified templates
// (the default and every archetype) are a single full-stack SSR app and
// take no platforms at all. The few non-unified monorepo templates list
// the platforms whose demo flow they actually ship. A unified template can
// also list `nativePlatforms`: passing --platforms with any of them scaffolds
// the monorepo instead (backend/<t> as apps/api plus one app per platform).
// ---------------------------------------------------------------------------

// The native apps a monorepo template can scaffold next to its backend.
const PLATFORMS_AVAILABLE = ["ios", "expo"];

const TEMPLATE_REGISTRY = {
	barebones: {
		blurb:
			"Notes app: list and editor, autosave, live sync between tabs, offline queue, one server function. One SSR app, one port. THE DEFAULT.",
		// `unified` templates are a single Pylon app (app.ts + app/ routes +
		// functions/), NOT a monorepo of apps/api + native apps. `pylon dev`
		// serves the SSR frontend and the API from one port. They take no
		// `--platforms` — the app IS the whole stack.
		platforms: [],
		unified: true,
	},
	saas: {
		blurb:
			"SaaS starter — server-rendered marketing landing + multi-tenant dashboard (orgs, members, tenant-scoped data), auth, billing. Reach for this to build a product.",
		platforms: [],
		unified: true,
	},
	todo: {
		blurb:
			"Live, optimistic todo list — guest auth, owner-scoped, one server, no Next.js.",
		platforms: [],
		unified: true,
	},
	mobile: {
		blurb:
			"App Store-ready mobile app — Expo Router, guest-first onboarding, Sign in with Apple/Google/email code, RevenueCat paywall, offline sync, EAS profiles + a submission checklist. Backend in apps/api.",
		platforms: ["expo"],
		unified: false,
	},
	consumer: {
		blurb:
			"Photo sharing — feed, explore, post pages, profiles, follows, likes, comments, and saves. One SSR app. --platforms ios,expo scaffolds native apps on a shared backend instead.",
		platforms: [],
		unified: true,
		nativePlatforms: ["ios", "expo"],
	},
	chat: {
		blurb:
			"Realtime chat — a live shared room, optimistic send. One SSR app, one port.",
		platforms: [],
		unified: true,
	},
	waitlist: {
		blurb:
			"Coming-soon landing — email capture + a LIVE signup counter (two tabs, no refresh) + owner dashboard. One SSR app.",
		platforms: [],
		unified: true,
	},
	"local-service": {
		blurb:
			"Appointment business — services + booking with LIVE slot availability (a slot greys out for everyone the instant it's booked) + owner dashboard. One SSR app.",
		platforms: [],
		unified: true,
	},
	restaurant: {
		blurb:
			"Restaurant — menu + reservations with LIVE table availability (each seating shows tables-left, greys to 'Full' instantly) + owner dashboard. One SSR app.",
		platforms: [],
		unified: true,
	},
	creator: {
		blurb:
			"Personal brand / creator — bio + offerings + a newsletter signup with a LIVE subscriber counter + owner dashboard. One SSR app.",
		platforms: [],
		unified: true,
	},
	shop: {
		blurb:
			"DTC store — product grid with LIVE inventory (stock ticks down, flips to 'Sold out' instantly), cart + real Stripe checkout (graceful no-key fallback) + owner dashboard (orders + stock). One SSR app.",
		platforms: [],
		unified: true,
	},
	agency: {
		blurb:
			"Design/dev studio — services, case-study portfolio, team + a project inquiry form. LIVE availability (hero shows open project slots; booking a lead from the dashboard drops it instantly) + owner pipeline. Clearly-marked photo placeholders. One SSR app.",
		platforms: [],
		unified: true,
	},
	marketplace: {
		blurb:
			"Two-sided marketplace — SSR browse grid + listing detail pages (SEO) with REALTIME offers, a live 'just listed' ticker, buy-now/make-offer/watch, and per-user inbox. Email/password auth, owner-stamped listings/offers. Multi-user (no single owner). One SSR app.",
		platforms: [],
		unified: true,
	},
	directory: {
		blurb:
			"Curated directory — LIVE full-text search + category facets (db.useSearch), community upvotes that tick up across tabs, and a moderated submit flow (deny-all PII → curator approves → public). Showcases Pylon FTS. One SSR app.",
		platforms: [],
		unified: true,
	},
	crm: {
		blurb:
			"Sales CRM — companies, contacts, and deals on a LIVE pipeline board: drag a deal and it moves on every teammate's board instantly. ⌘K search, activity timeline, weighted forecast, dense keyboard-first UI. Seeds a demo pipeline on first sign-in. One SSR app.",
		platforms: [],
		unified: true,
		// Invite-only: lib/team.ts lists the owner email (--owner-email).
		teamOnly: true,
	},
	helpdesk: {
		blurb:
			"Support inbox — tickets triaged by priority and SLA, a LIVE queue that reorders as breaches approach, shared threads with internal notes, and assignment that lands on every agent's screen at once. ⌘K search. Seeds a demo queue on first sign-in. One SSR app.",
		platforms: [],
		unified: true,
		// Invite-only: lib/team.ts lists the owner email (--owner-email).
		teamOnly: true,
	},
	invoices: {
		blurb:
			"Invoicing — clients, line items, and payments, with totals and ageing DERIVED rather than stored (integer cents throughout). Recording a payment flips the balance and status on every open tab. ⌘K search. Seeds a demo book, including an overdue and a part-paid invoice. One SSR app.",
		platforms: [],
		unified: true,
		// Invite-only: lib/team.ts lists the owner email (--owner-email).
		teamOnly: true,
	},
	inventory: {
		blurb:
			"Stock control — products plus an APPEND-ONLY movement ledger; on-hand is the sum of the ledger, never a mutable counter, so concurrent receipts can't lose units and every level is explainable. Reorder flags, valuation at cost, live across tabs. Seeds a demo shelf. One SSR app.",
		platforms: [],
		unified: true,
		// Invite-only: lib/team.ts lists the owner email (--owner-email).
		teamOnly: true,
	},
	projects: {
		blurb:
			"Client project delivery — a LIVE task board (drag and it moves on every teammate's board), plus time logged as an APPEND-ONLY ledger so concurrent entries can't be lost and every billed hour traces to who logged it. Budget tracking, billable rollups. Seeds two demo projects. One SSR app.",
		platforms: [],
		unified: true,
		// Invite-only: lib/team.ts lists the owner email (--owner-email).
		teamOnly: true,
	},
	"internal-tool": {
		blurb:
			"Internal tool for one team — invite-only sign-up, admin and member roles, and a request approval queue with a table, a detail sheet, an activity log, and approve and reject. Team and Settings pages. Seeds a demo queue on first sign-in. One SSR app.",
		platforms: [],
		unified: true,
		// Invite-only: lib/team.ts lists the owner email (--owner-email).
		teamOnly: true,
	},
	"ai-chat": {
		blurb:
			"AI chat — guests start chatting right away, replies stream through a server function (your key stays server-side), and history syncs across tabs and moves to the account on sign-in. Set ANTHROPIC_API_KEY or OPENAI_API_KEY to enable. One SSR app.",
		platforms: [],
		unified: true,
	},
	imessage: {
		blurb:
			"AI assistant people text over iMessage. Sendblue or a relay on your own Mac, an allowlist of who it answers, per-contact rate limits, notes and reminder tools on Pylon's agent(), and a live owner dashboard with iMessage-style threads. One SSR app.",
		platforms: [],
		unified: true,
	},
	"ai-studio": {
		blurb:
			"Generative media studio (image/audio/video) — a LIVE gallery that fills in as each background job finishes (pending card → result, synced across tabs). Owner-scoped generations; provider call + key stay server-side. Boots with a no-key placeholder; set REPLICATE_API_TOKEN for real image/audio/video. One SSR app.",
		platforms: [],
		unified: true,
	},
};
const TEMPLATES_AVAILABLE = Object.keys(TEMPLATE_REGISTRY);

/**
 * What you get when you don't choose.
 *
 * The smallest thing that runs, deliberately. Scaffolding somebody straight
 * into a multi-tenant SaaS app — orgs, members, billing, a marketing site —
 * means most of what they read on day one is scaffolding they didn't ask for
 * and have to delete. Reach for `saas` when you're actually building a
 * product; that's what it's for.
 */
const DEFAULT_TEMPLATE = "barebones";

/**
 * Retired template names, kept working so existing scripts and docs don't
 * break. `ssr` was the original name of the full-stack starter; `default` was
 * its name while it WAS the default — it isn't any more, and a template
 * literally called "default" that you don't get by default is worse than a
 * rename.
 */
const TEMPLATE_ALIASES = {
	ssr: "saas",
	default: "saas",
};

const resolveTemplate = (name) =>
	TEMPLATE_ALIASES[name] ?? name;

// ---------------------------------------------------------------------------
// CLI args + interactive prompts
// ---------------------------------------------------------------------------

const args = argv.slice(2);

// A plausible email: something@something.tld, no spaces.
const OWNER_EMAIL_RE = /^[^\s@]+@[^\s@]+\.[^\s@]+$/;

// Flags that take a value. `--flag value` and `--flag=value` are both accepted.
const VALUE_FLAGS = ["--template", "--platforms", "--owner-email"];

const flags = {
	pm: pickValue(args, "--bun", "--pnpm", "--yarn", "--npm")?.replace(/^--/, ""),
	template: takeValue(args, "--template"),
	platforms: takeValue(args, "--platforms"),
	// The email that may sign up to an invite-only template (teamOnly).
	ownerEmail: takeValue(args, "--owner-email"),
	skipInstall: args.includes("--skip-install"),
	// Install the Pylon skill and the design skills into the new project by
	// default. --no-skill skips them; --skill is still accepted as a no-op.
	skill: !args.includes("--no-skill"),
	help: args.includes("--help") || args.includes("-h"),
};

// Arguments that are neither a flag nor the value of a value flag.
const positionals = args.filter(
	(a, i) =>
		!a.startsWith("-") && !(i > 0 && VALUE_FLAGS.includes(args[i - 1])),
);

recoverNpmSwallowedFlags(flags, positionals, process.env);
flags.ownerEmail ??= process.env.PYLON_OWNER_EMAIL;

let projectName = positionals.shift();
if (positionals.length > 0) {
	console.error(
		`\nError: unexpected argument(s): ${positionals.join(" ")}\n` +
			`Usage: npm create @pylonsync/pylon@latest [name] -- [options]\n`,
	);
	exit(1);
}

function takeValue(arr, name) {
	const flagWithEq = arr.find((a) => a.startsWith(name + "="));
	if (flagWithEq) return flagWithEq.slice(name.length + 1);
	const idx = arr.indexOf(name);
	if (idx >= 0 && idx + 1 < arr.length && !arr[idx + 1].startsWith("--")) {
		return arr[idx + 1];
	}
	return undefined;
}

function pickValue(arr, ...candidates) {
	for (const c of candidates) {
		if (arr.includes(c)) return c;
	}
	return undefined;
}

/**
 * Restore the flags npm consumed.
 *
 * `npm create pkg name --template saas` (no `--` separator) does not pass
 * `--template` to this script. npm 7+ parses it as its own boolean option,
 * sets `npm_config_template=true`, and passes `saas` as a plain positional.
 * `--template=saas` arrives as `npm_config_template=saas` with no positional.
 * Boolean flags arrive as `npm_config_<name>=true`, and `--no-skill` as an
 * empty `npm_config_skill`.
 *
 * A value flag whose value cannot be identified is an error. The scaffold
 * does not continue on a default template the caller did not ask for.
 */
function recoverNpmSwallowedFlags(flags, positionals, env) {
	if (!(env.npm_config_user_agent ?? "").startsWith("npm/")) return;

	const isTemplate = (v) =>
		TEMPLATES_AVAILABLE.includes(resolveTemplate(v.toLowerCase()));
	const isPlatformList = (v) =>
		v
			.split(",")
			.every((p) => PLATFORMS_AVAILABLE.includes(p.trim().toLowerCase()));

	// `flag` is the option name (`owner-email`); npm reports it as
	// `npm_config_owner_email`. `key` is its field in `flags`.
	const recoverValue = (flag, key, accepts, valid) => {
		const raw = env[`npm_config_${flag.replaceAll("-", "_")}`];
		if (flags[key] !== undefined || raw === undefined || raw === "") return;
		if (raw !== "true") {
			flags[key] = raw;
			return;
		}
		// npm does not say which positional was the value. Exactly one must
		// qualify: with two, either could be the project name.
		const matches = positionals.filter(accepts);
		if (matches.length === 1) {
			flags[key] = positionals.splice(positionals.indexOf(matches[0]), 1)[0];
			return;
		}
		const problem =
			matches.length === 0
				? `its value is not a known ${flag} value`
				: `more than one argument is a ${flag} value (${matches.join(", ")})`;
		console.error(
			`\nError: npm consumed --${flag} and ${problem}.\n` +
				`Valid: ${valid}\n` +
				`Put "--" before the options so npm passes them on:\n` +
				`  npm create @pylonsync/pylon@latest my-app -- --${flag} <value>\n`,
		);
		exit(1);
	};
	recoverValue("template", "template", isTemplate, TEMPLATES_AVAILABLE.join(", "));
	recoverValue("platforms", "platforms", isPlatformList, PLATFORMS_AVAILABLE.join(", "));
	recoverValue("owner-email", "ownerEmail", (v) => OWNER_EMAIL_RE.test(v), "an email address");

	if (!flags.pm) {
		flags.pm = ["bun", "pnpm", "yarn", "npm"].find(
			(pm) => env[`npm_config_${pm}`] === "true",
		);
	}
	if (env.npm_config_skip_install === "true") flags.skipInstall = true;
	if (env.npm_config_skill === "" || env.npm_config_skill === "false") flags.skill = false;
	if (env.npm_config_skill === "true") flags.skill = true;
	if (env.npm_config_help === "true") flags.help = true;
}

if (flags.help) {
	const tmplLines = Object.entries(TEMPLATE_REGISTRY).map(
		([k, v]) =>
			`    ${k.padEnd(10)} ${v.blurb} (${v.unified ? "single app" : v.platforms.join(", ")})`,
	);
	process.stdout.write(`
Usage: npm create @pylonsync/pylon@latest [name] -- [options]

  npm needs the "--" before the options. bun, pnpm and yarn do not.

  --template <t>         ${TEMPLATES_AVAILABLE.join(" | ")}
${tmplLines.join("\n")}

  --platforms <list>     comma list: ${PLATFORMS_AVAILABLE.join(",")}
                         native apps for the mobile and consumer templates; every other
                         template is a single full-stack app and ignores it
  --owner-email <email>  for crm, helpdesk, invoices, inventory, projects and internal-tool: the email
                         that may sign up first. Teammates join by invite. Default: asks,
                         suggesting \`git config user.email\`
  --bun|--pnpm|--yarn|--npm
  --skip-install         scaffold only, don't run install
  --no-skill             skip adding the Pylon skill and the design skills (break-ui,
                         fix-layout-shift, mobile-native, review-animations, emil-design-eng,
                         ...) that are installed by default for Claude Code, Codex and Cursor

Examples:
  npm create @pylonsync/pylon@latest my-app                 # default — the smallest SSR app that runs
  npm create @pylonsync/pylon@latest my-app -- --template saas        # building a product? start here: landing + orgs + billing
  npm create @pylonsync/pylon@latest my-app -- --template mobile      # App Store-ready Expo app + backend: onboarding, sign-in, paywall
  npm create @pylonsync/pylon@latest my-app -- --template consumer --platforms ios,expo   # photo app: SwiftUI + Expo on one backend
  npm create @pylonsync/pylon@latest my-app -- --template todo        # live, optimistic todo (SSR, one port)
  npm create @pylonsync/pylon@latest my-app -- --template chat         # realtime live chat room
  npm create @pylonsync/pylon@latest my-app -- --template waitlist     # coming-soon landing + live signup counter
  npm create @pylonsync/pylon@latest my-app -- --template local-service # appointment business + live booking availability
  npm create @pylonsync/pylon@latest my-app -- --template restaurant   # restaurant menu + live reservation availability
  npm create @pylonsync/pylon@latest my-app -- --template creator      # personal brand + live newsletter subscriber count
  npm create @pylonsync/pylon@latest my-app -- --template shop         # DTC store + live inventory
  npm create @pylonsync/pylon@latest my-app -- --template agency       # studio/agency + live project availability
  npm create @pylonsync/pylon@latest my-app -- --template marketplace  # two-sided marketplace + realtime offers
  npm create @pylonsync/pylon@latest my-app -- --template directory    # searchable directory + facets + live upvotes
  npm create @pylonsync/pylon@latest my-app -- --template crm          # sales CRM — live pipeline board, ⌘K, activity timeline
  npm create @pylonsync/pylon@latest my-app -- --template helpdesk     # support inbox — SLA triage, shared threads, internal notes
  npm create @pylonsync/pylon@latest my-app -- --template invoices     # invoicing — line items, payments, derived ageing
  npm create @pylonsync/pylon@latest my-app -- --template inventory    # stock control — append-only ledger, reorder flags
  npm create @pylonsync/pylon@latest my-app -- --template projects     # client delivery — task board, time tracking, budgets
  npm create @pylonsync/pylon@latest my-app -- --template internal-tool # team-only internal tool — roles, approval queue
  npm create @pylonsync/pylon@latest my-app -- --template ai-chat      # streaming LLM chat + synced history
  npm create @pylonsync/pylon@latest my-app -- --template ai-studio    # generative media studio + live gallery
`);
	exit(0);
}

const rl = createInterface({ input: stdin, output: stdout });

/**
 * Prompt, treating Ctrl+D / Ctrl+C as a deliberate cancel.
 *
 * readline rejects the pending question with an AbortError, which at top
 * level in an ESM script surfaces as an unhandled rejection — so someone who
 * changes their mind at the template picker gets a Node stack trace instead
 * of "cancelled". Nothing has been written to disk at this point, so say so
 * and leave quietly.
 */
async function ask(question) {
	try {
		return await rl.question(question);
	} catch (err) {
		if (err?.code === "ABORT_ERR") {
			stdout.write("\nCancelled — nothing was created.\n");
			rl.close();
			exit(0);
		}
		throw err;
	}
}
// Non-interactive stdin (CI, piped, `| npm create …`): never block on a prompt.
// Fall back to the same defaults the interactive path uses. The skill-install
// below already gates on `stdin.isTTY`; the INPUT prompts must too — without
// this, `npm create @pylonsync/pylon my-app` (or any partial-flag invocation)
// HANGS forever in CI waiting on input that never comes.
const isInteractive = !!stdin.isTTY;
if (!projectName) {
	projectName =
		(isInteractive ? (await ask("Project name: ")).trim() : "") ||
		"my-pylon-app";
}
if (!flags.template) {
	if (isInteractive) {
		const lines = Object.entries(TEMPLATE_REGISTRY)
			.map(([k, v]) => `  ${k.padEnd(13)} ${v.blurb}`)
			.join("\n");
		process.stdout.write(`\n${lines}\n`);
		const ans = (
			await ask(
				`Template (${TEMPLATES_AVAILABLE.join(", ")}) [${DEFAULT_TEMPLATE}]: `,
			)
		)
			.trim()
			.toLowerCase();
		const picked = resolveTemplate(ans);
		flags.template = TEMPLATES_AVAILABLE.includes(picked)
			? picked
			: DEFAULT_TEMPLATE;
	} else {
		console.log(`Non-interactive stdin — using --template ${DEFAULT_TEMPLATE}.`);
		flags.template = DEFAULT_TEMPLATE;
	}
}
flags.template = resolveTemplate(flags.template);
// `unified` templates (default) are a single app, not a monorepo — they take
// no platforms. Skip the platform prompt + validation for them entirely,
// unless the template has native apps and --platforms names one of them
// (any other platform list is ignored, as for every unified template).
const templateEntry = TEMPLATE_REGISTRY[flags.template];
const requestedPlatforms = (flags.platforms ?? "")
	.split(",")
	.map((p) => p.trim().toLowerCase())
	.filter(Boolean);
const wantsNative = requestedPlatforms.some((p) =>
	(templateEntry?.nativePlatforms ?? []).includes(p),
);
const isUnified = templateEntry?.unified === true && !wantsNative;
if (!isUnified && !flags.platforms) {
	const supported = TEMPLATE_REGISTRY[flags.template].platforms.join(", ");
	const ans = isInteractive
		? (
				await ask(
					`Platforms for ${flags.template} (${supported}, comma-separated) [${supported.split(", ")[0]}]: `,
				)
			).trim()
		: "";
	flags.platforms = ans || TEMPLATE_REGISTRY[flags.template].platforms[0];
}
if (!flags.pm) {
	const detected = detectPackageManager();
	const def = detected ?? "bun";
	if (isInteractive) {
		const choice = (
			await ask(`Package manager (bun, pnpm, yarn, npm) [${def}]: `)
		)
			.trim()
			.toLowerCase();
		flags.pm = ["bun", "pnpm", "yarn", "npm"].includes(choice) ? choice : def;
	} else {
		flags.pm = def;
	}
}
// Invite-only templates need one email that may sign up, or nobody can.
if (templateEntry?.teamOnly && !flags.ownerEmail) {
	const suggested = gitUserEmail();
	if (isInteractive) {
		const ans = (
			await ask(
				`Your email (it can sign up; invite teammates in the app)${suggested ? ` [${suggested}]` : ""}: `,
			)
		).trim();
		flags.ownerEmail = ans || suggested;
	} else {
		flags.ownerEmail = suggested;
	}
}
if (flags.ownerEmail) {
	flags.ownerEmail = flags.ownerEmail.trim().toLowerCase();
	if (!OWNER_EMAIL_RE.test(flags.ownerEmail)) {
		console.error(`\nError: --owner-email "${flags.ownerEmail}" is not an email address.\n`);
		exit(1);
	}
}
rl.close();

// Unified templates own no platforms — they ARE the whole app. For
// everything else, parse + validate the platform list.
const platforms = isUnified
	? []
	: (flags.platforms ?? TEMPLATE_REGISTRY[flags.template].platforms[0])
			.split(",")
			.map((p) => p.trim().toLowerCase())
			.filter(Boolean);
if (!isUnified) {
	const unknownPlatforms = platforms.filter(
		(p) => !PLATFORMS_AVAILABLE.includes(p),
	);
	if (unknownPlatforms.length > 0) {
		console.error(
			`\nError: unknown platform(s): ${unknownPlatforms.join(", ")}. Valid: ${PLATFORMS_AVAILABLE.join(", ")}\n`,
		);
		exit(1);
	}
	if (platforms.length === 0) {
		console.error(`\nError: at least one platform required.\n`);
		exit(1);
	}
}
if (!TEMPLATES_AVAILABLE.includes(flags.template)) {
	console.error(
		`\nError: unknown template "${flags.template}". Valid: ${TEMPLATES_AVAILABLE.join(", ")}\n`,
	);
	exit(1);
}

// Reject combos a template doesn't yet support — better to fail loud
// than to scaffold an incomplete tree.
const supportedPlatforms = wantsNative
	? TEMPLATE_REGISTRY[flags.template].nativePlatforms
	: TEMPLATE_REGISTRY[flags.template].platforms;
const invalidForTemplate = platforms.filter(
	(p) => !supportedPlatforms.includes(p),
);
if (invalidForTemplate.length > 0) {
	console.error(
		`\nError: template "${flags.template}" doesn't support platform(s): ${invalidForTemplate.join(", ")}.\n` +
			`       supported: ${supportedPlatforms.join(", ")}\n`,
	);
	exit(1);
}

// Some PMs reject the `workspace:` protocol. Bun/pnpm/yarn berry
// understand it and rewrite to the local sibling version at install
// time. npm errors EUNSUPPORTEDPROTOCOL ("Unsupported URL Type").
// For npm, emit "*" — npm's own workspaces feature still resolves
// it to the local sibling because the workspace package is in the
// root's `workspaces` list.
const usesWorkspaceProtocol = flags.pm !== "npm";
const workspaceDepSpec = usesWorkspaceProtocol ? "workspace:*" : "*";

const root = resolve(cwd(), projectName);
if (existsSync(root) && readdirSync(root).length > 0) {
	console.error(`\nError: ${root} already exists and is not empty.\n`);
	exit(1);
}
mkdirSync(root, { recursive: true });

console.log(
	`\nCreating ${projectName} (${flags.template}${isUnified ? "" : `, ${platforms.join(" + ")}`}) in ${root}\n`,
);

// ---------------------------------------------------------------------------
// Substitution table — used by every template file copy. Names that
// only make sense for some platforms (e.g. PASCAL for Swift) are still
// computed unconditionally; the unused replacements are no-ops.
// ---------------------------------------------------------------------------

const APP_NAME = projectName;
const APP_NAME_KEBAB = APP_NAME.replace(/[^a-z0-9]+/gi, "-").toLowerCase();
const APP_NAME_SNAKE = APP_NAME.replace(/[^a-z0-9]+/gi, "_").toLowerCase();
const APP_NAME_PASCAL = APP_NAME.replace(/(^|[^a-z0-9])([a-z0-9])/gi, (_, _s, c) =>
	c.toUpperCase(),
).replace(/[^A-Za-z0-9]/g, "");

const SUBS = {
	__APP_NAME__: APP_NAME,
	__APP_NAME_KEBAB__: APP_NAME_KEBAB,
	__APP_NAME_SNAKE__: APP_NAME_SNAKE,
	__APP_NAME_PASCAL__: APP_NAME_PASCAL,
	__PYLON_VERSION__: PYLON_VERSION,
	__WORKSPACE_DEP__: workspaceDepSpec,
	__RUN_DEV__: flags.pm === "npm" ? "npm run dev" : `${flags.pm} run dev`,
	// Empty when no email is known: the app then stops at codegen and says
	// to add one to lib/team.ts.
	__OWNER_EMAIL__: flags.ownerEmail ?? "",
};

// Filenames that contain placeholders get renamed AFTER copy. Keeps
// the loader simple — copy the directory tree raw, then rename any
// file/dir whose name has a placeholder.
function substituteString(s) {
	let out = s;
	for (const [k, v] of Object.entries(SUBS)) {
		out = out.split(k).join(v);
	}
	return out;
}

function substituteFile(absPath) {
	// Skip binary-ish files — we only ever ship text in templates,
	// but be safe in case someone drops a PNG icon in later.
	const buf = readFileSync(absPath);
	for (let i = 0; i < Math.min(buf.length, 8000); i++) {
		if (buf[i] === 0) return;
	}
	const before = buf.toString("utf8");
	const after = substituteString(before);
	if (before !== after) writeFileSync(absPath, after);
}

function walkAndSubstitute(dir) {
	for (const entry of readdirSync(dir)) {
		const abs = join(dir, entry);
		let renamed = substituteString(entry);
		// npm strips a literal `.gitignore` from published tarballs, so
		// templates ship it as `gitignore` and we restore the dot at
		// scaffold time — otherwise the new project has no ignore file
		// and node_modules / .pylon / *.db get committed.
		if (renamed === "gitignore") renamed = ".gitignore";
		// `bun publish` (which the release uses) strips a literal
		// `bunfig.toml` — it treats it as Bun's own runtime config and
		// refuses to ship it in a package. Templates ship it as `bunfig`
		// and we restore the `.toml` here, so the happy-dom test preload
		// actually lands and component tests can render.
		if (renamed === "bunfig") renamed = "bunfig.toml";
		let target = abs;
		if (renamed !== entry) {
			target = join(dir, renamed);
			renameSync(abs, target);
		}
		const st = statSync(target);
		if (st.isDirectory()) walkAndSubstitute(target);
		else if (st.isFile()) substituteFile(target);
	}
}

function copyTemplate(srcSubpath, destSubpath = "") {
	const src = join(TEMPLATES, srcSubpath);
	if (!existsSync(src)) return false;
	const dest = destSubpath ? join(root, destSubpath) : root;
	mkdirSync(dest, { recursive: true });
	cpSync(src, dest, { recursive: true });
	return true;
}

// Like copyTemplate but FATAL when the source is missing. A required
// template dir that isn't on disk means a corrupt/partial create-pylon
// install (or a published tarball that dropped files) — historically this
// scaffolded an EMPTY project and STILL printed "✓ Created", sending the
// user to a dead `pylon dev` with no clue why. Fail loud + actionable
// instead. (The @pylonsync/client publish-drop that broke the default
// scaffold is exactly this failure mode.)
function mustCopy(srcSubpath, destSubpath = "", label = srcSubpath) {
	if (!copyTemplate(srcSubpath, destSubpath)) {
		console.error(
			`\nError: template files for "${label}" are missing from this install\n` +
				`       (expected ${join(TEMPLATES, srcSubpath)}).\n` +
				`       This usually means a corrupt or partial create-pylon install.\n` +
				`       Re-run with @latest:  npm create @pylonsync/pylon@latest\n` +
				`       or report it:         support@pylonsync.com\n`,
		);
		exit(1);
	}
}

// ---------------------------------------------------------------------------
// Apply templates in order:
//   1. _root            — gitignore, env.example, README
//   2. backend/<t>      — apps/api/* always present (one per template)
//   3. <platform>/<t>   — one per requested platform under apps/<platform>/
//   4. Root package.json — generated, not templated
// ---------------------------------------------------------------------------

if (isUnified) {
	// Single unified app: app.ts + app/ routes + functions/, served by
	// `pylon dev` (frontend + API, one port). The template ships its own
	// package.json — no monorepo root, no turbo, no workspaces.
	mustCopy(flags.template);
	// Every template with a web frontend gets the same shadcn component kit
	// (ui-sdk base): components/ui, hooks, lib/utils.ts and components.json.
	if (existsSync(join(TEMPLATES, flags.template, "app"))) mustCopy("_ui");
} else {
	mustCopy("_root");
	mustCopy(`backend/${flags.template}`);

	for (const p of platforms) mustCopy(`${p}/${flags.template}`);
}

walkAndSubstitute(root);

// Agent rules: one file for every template, kept short on purpose. A blinded
// eval found the 21 KB per-template AGENTS.md and the 106 KB skill made agents
// no better than these lines (the CLAUDE.md import lets Claude Code read it).
{
	const source = join(HERE, "..", "agents", isUnified ? "app.md" : "monorepo.md");
	const rules = readFileSync(source, "utf8").replaceAll("{{PM}}", flags.pm);
	writeFileSync(join(root, "AGENTS.md"), rules);
	writeFileSync(join(root, "CLAUDE.md"), "@AGENTS.md\n");
}

// ---------------------------------------------------------------------------
// Root package.json — generated based on selected platforms (monorepo
// templates only). Unified templates ship their own single-app
// package.json, so skip this entirely.
// ---------------------------------------------------------------------------

if (!isUnified) {
	// Turborepo orchestrates the workspace. `turbo dev` runs the `dev`
	// task in every package that defines one (apps/api always; apps/expo
	// when scaffolded). The iOS app is not `turbo dev`-shaped (Xcode and
	// `swift run` block), so it gets its own script. turbo.json ships in
	// _root/, so it's already in the project.
	const helperScripts = {};
	if (platforms.includes("ios")) {
		helperScripts["dev:ios"] =
			"echo 'cd apps/ios && xcodegen generate && open *.xcodeproj  (or: swift run for a quick macOS preview)'";
	}

	// Turbo 2.x refuses to run without packageManager set. Pick a recent-
	// stable for whichever PM the user picked. npm doesn't enforce this
	// field but turbo still expects it to be present.
	const PACKAGE_MANAGERS = {
		bun: "bun@1.4.4",
		pnpm: "pnpm@9.12.0",
		yarn: "yarn@4.5.0",
		npm: "npm@10.9.0",
	};

	const rootPkg = {
		name: APP_NAME_KEBAB,
		private: true,
		type: "module",
		packageManager: PACKAGE_MANAGERS[flags.pm],
		workspaces: ["apps/*"],
		scripts: {
			dev: "turbo dev",
			build: "turbo build",
			check: "turbo check",
			lint: "turbo lint",
			...helperScripts,
		},
		devDependencies: {
			turbo: "^2.3.0",
		},
	};
	writeFileSync(
		join(root, "package.json"),
		JSON.stringify(rootPkg, null, 2) + "\n",
	);
}

// ---------------------------------------------------------------------------
// Optional: install dependencies
// ---------------------------------------------------------------------------

if (!flags.skipInstall) {
	console.log(`Installing dependencies with ${flags.pm}...`);
	const { spawnSync } = await import("node:child_process");
	const result = spawnSync(flags.pm, ["install"], {
		cwd: root,
		stdio: "inherit",
	});
	if (result.status !== 0) {
		console.warn(
			`\n${flags.pm} install exited with code ${result.status}. Re-run from ${projectName}/.\n`,
		);
	}
}

// ---------------------------------------------------------------------------
// Optional: install the Pylon skill and the design skills into the project's
// coding agent.
//
// The design skills are Emil Kowalski's (github.com/emilkowalski/skills, MIT):
// break-ui, fix-layout-shift, mobile-native, review-animations,
// emil-design-eng, and the rest of that repo. AGENTS.md tells the agent the
// order to run the UI review skills in.
//
// On a TTY the skills.sh CLI installs each repo and asks which agents to
// install to. Without a TTY that prompt cancels the install, and the CLI
// needs git, which slim CI and container images do not have. So the package
// also carries the skill files, and the scaffolder writes them to
// .agents/skills/<name> (read by Codex, Cursor and the other agents that use
// that directory) with a link from .claude/skills/<name> for Claude Code.
// That is the same layout the CLI produces.
// ---------------------------------------------------------------------------

const SKILL_REPO = "pylonsync/pylon-skills";
const DESIGN_SKILL_REPO = "emilkowalski/skills";
const SKILL_INSTALL_CMD = `npx skills add ${SKILL_REPO} && npx skills add ${DESIGN_SKILL_REPO} --skill '*'`;
// skill/ is copied in when the package is published. A source checkout reads
// the canonical file.
const BUNDLED_PYLON_SKILL = [
	join(HERE, "..", "skill"),
	join(HERE, "..", "..", "..", "skills", "pylon"),
].find((dir) => existsSync(join(dir, "SKILL.md")));
// design-skills/ is checked in; scripts/sync-design-skills.mjs updates it.
const BUNDLED_DESIGN_SKILLS = join(HERE, "..", "design-skills");

async function runSkillsCli(repo, extraArgs) {
	const { spawnSync } = await import("node:child_process");
	const result = spawnSync(
		"npx",
		["-y", "skills", "add", repo, ...extraArgs],
		{
			cwd: root,
			stdio: stdin.isTTY ? "inherit" : ["ignore", "inherit", "inherit"],
			shell: process.platform === "win32",
		},
	);
	return result.status === 0;
}

/** Copy the skill in `src` to .agents/skills/<name> and link it for Claude Code. */
function writeBundledSkill(name, src) {
	const dir = join(root, ".agents", "skills", name);
	mkdirSync(dir, { recursive: true });
	cpSync(src, dir, { recursive: true });
	const claudeSkills = join(root, ".claude", "skills");
	const claudeLink = join(claudeSkills, name);
	mkdirSync(claudeSkills, { recursive: true });
	if (!existsSync(claudeLink)) {
		try {
			symlinkSync(join("..", "..", ".agents", "skills", name), claudeLink, "dir");
		} catch {
			// Windows without the symlink privilege.
			cpSync(src, claudeLink, { recursive: true });
		}
	}
}

function writeBundledPylonSkill() {
	if (!BUNDLED_PYLON_SKILL) return false;
	writeBundledSkill("pylon", BUNDLED_PYLON_SKILL);
	return true;
}

const DESIGN_SKILLS_SOURCE = existsSync(join(BUNDLED_DESIGN_SKILLS, "SOURCE.json"))
	? JSON.parse(readFileSync(join(BUNDLED_DESIGN_SKILLS, "SOURCE.json"), "utf8"))
	: null;
const DESIGN_LICENSE_NAME = "LICENSE.emilkowalski-skills";

function writeBundledDesignSkills() {
	if (!DESIGN_SKILLS_SOURCE) return false;
	for (const name of DESIGN_SKILLS_SOURCE.skills) {
		writeBundledSkill(name, join(BUNDLED_DESIGN_SKILLS, name));
	}
	return true;
}

/**
 * Skill directories under `base` that hold an installed copy of `skill`. The
 * skills CLI and the bundled copy write `<agent dir>/…/skills/<name>/SKILL.md`
 * inside a dot directory, at most `depth` levels in (`.agents/skills`,
 * `.tabnine/agent/skills`).
 */
function skillDirsHolding(skill, base, depth) {
	const dirs = [];
	const walk = (dir, left) => {
		let entries;
		try {
			entries = readdirSync(dir, { withFileTypes: true });
		} catch {
			return;
		}
		for (const entry of entries) {
			if (!entry.isDirectory() || entry.name === "node_modules" || entry.name === ".git") continue;
			const path = join(dir, entry.name);
			if (entry.name === "skills" && existsSync(join(path, skill, "SKILL.md"))) dirs.push(path);
			else if (left > 1) walk(path, left - 1);
		}
	};
	let entries;
	try {
		entries = readdirSync(base, { withFileTypes: true });
	} catch {
		return dirs;
	}
	for (const entry of entries) {
		if (entry.isDirectory() && entry.name.startsWith(".") && entry.name !== ".git") {
			walk(join(base, entry.name), depth);
		}
	}
	return dirs;
}

const projectSkillDirs = (skill) => skillDirsHolding(skill, root, 3);
// A global install, chosen in the CLI prompt, lands in the home directory:
// ~/.agents/skills or ~/.config/<agent>/skills. Two levels keeps the walk out
// of large caches.
const globalSkillDirs = (skill) => skillDirsHolding(skill, homedir(), 2);

/**
 * Each global skill directory holding `skill`, with an id that changes when
 * an install writes it. A linked skill (two agents sharing one copy) is
 * identified by the link itself, so updating the shared target does not mark
 * every agent that links to it; a copied skill by its SKILL.md.
 */
function globalSkillFiles(skill) {
	const files = new Map();
	for (const dir of globalSkillDirs(skill)) {
		try {
			const entry = join(dir, skill);
			const link = lstatSync(entry);
			const st = link.isSymbolicLink() ? link : statSync(join(entry, "SKILL.md"));
			const target = link.isSymbolicLink() ? readlinkSync(entry) : "";
			files.set(dir, `${target}:${st.ino}:${st.mtimeMs}:${st.ctimeMs}`);
		} catch {
			// Removed between the walk and the stat.
		}
	}
	return files;
}

/**
 * Install one repo's skills. Returns the skill directories this run wrote
 * `probe` to; an empty list means nothing was installed. On a TTY the skills
 * CLI asks which agents to install to, and a user who cancels gets nothing;
 * the bundled copy is only for when the CLI fails. Without a TTY the bundled
 * copy comes first, then the CLI with no prompts.
 *
 * The bundled copy writes only to the project. The CLI can also write to the
 * home directory, so a CLI run counts each global copy that is new or whose
 * SKILL.md changed, and not one that was already there untouched.
 */
async function installSkills(repo, cliArgs, writeBundled, probe) {
	const runCli = async (args) => {
		const before = globalSkillFiles(probe);
		const ok = await runSkillsCli(repo, args);
		const written = [...globalSkillFiles(probe)]
			.filter(([dir, id]) => before.get(dir) !== id)
			.map(([dir]) => dir);
		return { ok, written };
	};
	let global = [];
	if (stdin.isTTY) {
		const cli = await runCli(cliArgs);
		global = cli.written;
		if (!cli.ok) writeBundled();
	} else if (!writeBundled()) {
		global = (
			await runCli([
				...cliArgs,
				"-y",
				...["claude-code", "codex", "cursor"].flatMap((agent) => ["-a", agent]),
			])
		).written;
	}
	return [...new Set([...projectSkillDirs(probe), ...global])];
}

let skillInstalled = false;
let designSkillsInstalled = false;
if (flags.skill) {
	console.log("\nAdding the Pylon skill to your coding agent...");
	skillInstalled = (await installSkills(SKILL_REPO, [], writeBundledPylonSkill, "pylon")).length > 0;
	if (!skillInstalled) console.warn("\nThe Pylon skill was not added.");
	console.log("\nAdding the design skills to your coding agent...");
	const designDirs = await installSkills(
		DESIGN_SKILL_REPO,
		["--skill", "*"],
		writeBundledDesignSkills,
		"break-ui",
	);
	designSkillsInstalled = designDirs.length > 0;
	if (DESIGN_SKILLS_SOURCE) {
		// The skills are MIT. The CLI copies only the skill folders, so the
		// license is written next to every copy this run made, whichever path
		// installed it.
		for (const dir of designDirs) {
			copyFileSync(join(BUNDLED_DESIGN_SKILLS, "LICENSE"), join(dir, DESIGN_LICENSE_NAME));
		}
	}
	if (!designSkillsInstalled) console.warn("\nThe design skills were not added.");
}

// ---------------------------------------------------------------------------
// Final instructions
// ---------------------------------------------------------------------------

const runDev = flags.pm === "npm" ? "npm run dev" : `${flags.pm} run dev`;

const platformLines = [];
if (isUnified)
	platformLines.push("  → app      http://localhost:4321  (SSR frontend + API, one port)");
else
	platformLines.push("  → api      http://localhost:4321  (Pylon control plane)");
if (platforms.includes("expo"))
	platformLines.push(`  → expo     ${runDev}  (Metro + simulator, alongside the api)`);
if (platforms.includes("ios"))
	platformLines.push(`  → ios      cd apps/ios && xcodegen generate && open *.xcodeproj`);

const layoutLines = isUnified
	? [
			"  app.ts            data model + manifest (entities, functions, routes)",
			"  app/              file-based SSR routes (app/page.tsx → /)",
			"  app/layout.tsx    root layout (receives url + auth)",
			"  components/       reusable components; components/ui is built on ui-sdk",
			"  functions/        server functions (query/action)",
			"  /internal/design, /internal/components   design tokens and the component gallery",
		]
	: ["  apps/api          schema + functions/ handlers"];
if (platforms.includes("ios"))
	layoutLines.push("  apps/ios          Swift / SwiftUI (iOS)");
if (platforms.includes("expo"))
	layoutLines.push("  apps/expo         Expo + React Native");

const skillLine = !flags.skill
	? ""
	: skillInstalled && designSkillsInstalled
		? "\nPylon skill and design skills added to your coding agent (Claude Code / Codex / Cursor).\n"
		: `\nAdd the skills to your coding agent:\n  cd ${projectName} && ${SKILL_INSTALL_CMD}\n`;

// Coding agents (Claude Code / Cursor / Codex) read AGENTS.md on their own.
const agentsLine = existsSync(join(root, "AGENTS.md"))
	? "AGENTS.md has the rules your coding agent reads first.\n"
	: "";

console.log(`
✓ Created ${projectName}

  cd ${projectName}
  ${runDev}

${platformLines.join("\n")}

Layout:
${layoutLines.join("\n")}
${skillLine}${agentsLine}Docs: https://docs.pylonsync.com
`);

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/** `git config user.email`, or undefined. */
function gitUserEmail() {
	try {
		const out = execFileSync("git", ["config", "user.email"], {
			encoding: "utf8",
			stdio: ["ignore", "pipe", "ignore"],
		}).trim();
		return OWNER_EMAIL_RE.test(out) ? out.toLowerCase() : undefined;
	} catch {
		return undefined;
	}
}

function detectPackageManager() {
	const ua = process.env.npm_config_user_agent ?? "";
	if (ua.startsWith("bun")) return "bun";
	if (ua.startsWith("pnpm")) return "pnpm";
	if (ua.startsWith("yarn")) return "yarn";
	if (ua.startsWith("npm")) return "npm";
	return null;
}

