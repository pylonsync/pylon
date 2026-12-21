// create-pylon scaffolder tests. Node's built-in runner only — this package
// ships zero runtime/dev deps on purpose (it's invoked via `npm create`, which
// only guarantees a node binary). Run with `node --test`.
//
// Focus: the missing-template guard (#359). copyTemplate() returns false when a
// template dir isn't on disk; the unified scaffold path used to IGNORE that and
// still print "✓ Created", handing the user an empty project + a dead
// `pylon dev`. mustCopy() now fails loud. These tests pin both halves: a real
// template scaffolds a bootable tree, and a missing template exits non-zero
// without claiming success.

import { test } from "node:test";
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import {
	copyFileSync,
	lstatSync,
	mkdirSync,
	mkdtempSync,
	existsSync,
	readFileSync,
	readdirSync,
	realpathSync,
	writeFileSync,
} from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { dirname, join, relative, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { fromMarkdown } from "mdast-util-from-markdown";

const HERE = dirname(fileURLToPath(import.meta.url));
const CLI = resolve(HERE, "..", "bin", "create-pylon.js");

function runScaffold({ name, template, cwd, templatesDir, platforms, ownerEmail }) {
	// Pass EVERY flag the scaffolder would otherwise prompt for (name positional,
	// --template, --bun for the package manager) so the run is fully
	// non-interactive; --skip-install keeps it offline. input:"" is a belt-and-
	// suspenders EOF in case a prompt branch is ever added.
	const env = { ...process.env };
	if (templatesDir) env.PYLON_CREATE_TEMPLATES_DIR = templatesDir;
	return spawnSync(
		process.execPath,
		[
			CLI,
			name,
			"--template",
			template,
			"--bun",
			"--skip-install",
			...(platforms ? ["--platforms", platforms] : []),
			...(ownerEmail ? ["--owner-email", ownerEmail] : []),
		],
		{ cwd, env, encoding: "utf8", input: "" },
	);
}

test("scaffolds a real unified template into a bootable tree", () => {
	const dir = mkdtempSync(join(tmpdir(), "cp-ok-"));
	const res = runScaffold({ name: "myapp", template: "barebones", cwd: dir });
	assert.equal(res.status, 0, `expected exit 0, got ${res.status}\n${res.stderr}`);
	const root = join(dir, "myapp");
	// A unified template MUST land app.ts + package.json + an app/ route dir —
	// the three things `pylon dev` needs to boot. An empty scaffold has none.
	assert.ok(existsSync(join(root, "package.json")), "package.json missing");
	assert.ok(existsSync(join(root, "app.ts")), "app.ts missing");
	assert.ok(existsSync(join(root, "app")), "app/ dir missing");
	// gitignore must be restored to its dotted name (npm strips literal
	// .gitignore from tarballs; the scaffolder renames `gitignore` -> `.gitignore`).
	assert.ok(existsSync(join(root, ".gitignore")), ".gitignore not restored");
	// Placeholder substitution ran: no raw __APP_NAME__ tokens survive.
	const pkg = readFileSync(join(root, "package.json"), "utf8");
	assert.ok(!pkg.includes("__APP_NAME__"), "placeholder left unsubstituted");
});

test("all template Git rules protect local credentials", () => {
	const root = mkdtempSync(join(tmpdir(), "cp-key-ignore-"));
	assert.equal(spawnSync("git", ["init", "-q"], { cwd: root }).status, 0);
	const templates = resolve(HERE, "../templates");
	for (const name of readdirSync(templates)) {
		const rules = join(templates, name, "gitignore");
		if (!existsSync(rules)) continue;
		copyFileSync(rules, join(root, ".gitignore"));
		const paths = [
			["oidc-signing-key.pem", 0],
			["keys/sessions.db.oidc-key.pem", 0],
			["keys/public-ca.pem", 1],
			["apps/api/.env.production", 0],
			["apps/api/.env.example", 1],
			["apps/api/.env.production.example", 1],
			// The fix-layout-shift script saves a signed-in session here.
			["auth.json", 0],
			["apps/api/auth.json", 0],
			["out/layout-shift/before/report.md", 0],
		];
		for (const [path, status] of paths) {
			const result = spawnSync(
				"git", ["check-ignore", "-q", "--", path],
				{ cwd: root, env: { ...process.env, GIT_CONFIG_GLOBAL: join(root, "empty-config"), GIT_CONFIG_NOSYSTEM: "1" } },
			);
			assert.equal(result.status, status, name + "/" + path);
		}
	}
});

test("every scaffold gets the one canonical AGENTS.md and a CLAUDE.md that imports it", () => {
	const agentsDir = resolve(HERE, "..", "agents");
	for (const [template, platforms, file] of [
		["barebones", undefined, "app.md"],
		["saas", undefined, "app.md"],
		["imessage", undefined, "app.md"],
		["mobile", "expo", "monorepo.md"],
	]) {
		const dir = mkdtempSync(join(tmpdir(), "cp-agents-"));
		const res = runScaffold({ name: "myapp", template, cwd: dir, platforms });
		assert.equal(res.status, 0, res.stderr);
		const root = join(dir, "myapp");
		const want = readFileSync(join(agentsDir, file), "utf8").replaceAll("{{PM}}", "bun");
		assert.equal(readFileSync(join(root, "AGENTS.md"), "utf8"), want, template);
		assert.equal(readFileSync(join(root, "CLAUDE.md"), "utf8"), "@AGENTS.md\n", template);
	}
});

test("non-interactive run with NO optional flags completes on defaults (never hangs)", () => {
	// #360: the name/template/platforms/pm/skill prompts must not block on a
	// non-TTY stdin. spawnSync gives the child a piped (non-TTY) stdin, so this
	// reproduces CI. Pre-fix it hung on the template prompt forever; the 30s
	// timeout would fire and spawnSync returns signal=SIGTERM, status=null.
	const dir = mkdtempSync(join(tmpdir(), "cp-noninteractive-"));
	const res = spawnSync(
		process.execPath,
		// ONLY the project name — every other choice must fall back to a default.
		[CLI, "myapp", "--skip-install"],
		{ cwd: dir, env: { ...process.env }, encoding: "utf8", input: "", timeout: 30000 },
	);
	assert.equal(
		res.signal,
		null,
		`scaffolder hung on a prompt in non-TTY (killed by timeout): signal=${res.signal}`,
	);
	assert.equal(res.status, 0, `expected clean exit, got ${res.status}\n${res.stderr}`);
	const root = join(dir, "myapp");
	// Defaulted to --template default → a bootable unified app.
	assert.ok(existsSync(join(root, "package.json")), "package.json missing");
	assert.ok(existsSync(join(root, "app.ts")), "app.ts missing (default template)");
});

test("missing template dir fails LOUD instead of scaffolding an empty project", () => {
	// Point the scaffolder at an empty templates dir so `barebones` (a valid
	// registry name) has no files on disk — the exact shape of a tarball
	// publish-drop / corrupt install.
	const emptyTemplates = mkdtempSync(join(tmpdir(), "cp-empty-templates-"));
	const dir = mkdtempSync(join(tmpdir(), "cp-miss-"));
	const res = runScaffold({
		name: "broken",
		template: "barebones",
		cwd: dir,
		templatesDir: emptyTemplates,
	});
	assert.notEqual(res.status, 0, "missing template must exit non-zero");
	const out = (res.stdout || "") + (res.stderr || "");
	assert.match(out, /missing from this install/, "no actionable error printed");
	// The cardinal sin this guards: NEVER claim success on an empty scaffold.
	assert.doesNotMatch(out, /✓ Created/, 'printed "✓ Created" for an empty scaffold');
	// And it must not leave a half-written project tree the user might run.
	const root = join(dir, "broken");
	if (existsSync(root)) {
		assert.ok(
			!existsSync(join(root, "package.json")),
			"left a package.json behind for a failed scaffold",
		);
		// At most an empty dir; certainly no bootable files.
		assert.equal(
			readdirSync(root).length,
			0,
			"failed scaffold left files behind",
		);
	}
});

test("the mobile template scaffolds a backend + an Expo app with the store flow", () => {
	const dir = mkdtempSync(join(tmpdir(), "cp-mobile-"));
	const res = runScaffold({ name: "myapp", template: "mobile", cwd: dir });
	assert.equal(res.status, 0, `expected exit 0, got ${res.status}\n${res.stderr}`);
	const root = join(dir, "myapp");
	// The platform defaults to expo for this template (no --platforms given).
	for (const f of [
		"package.json",
		"apps/api/app.ts",
		"apps/api/functions/createNote.ts",
		"apps/api/functions/deleteMyData.ts",
		"apps/api/lib/site.ts",
		"apps/api/app/(site)/page.tsx",
		"apps/api/app/(site)/privacy/page.tsx",
		"apps/api/app/(site)/terms/page.tsx",
		"apps/api/app/(site)/support/page.tsx",
		"apps/api/functions/revenuecatWebhook.ts",
		"apps/expo/app.config.ts",
		"apps/expo/eas.json",
		"apps/expo/STORE.md",
		"apps/expo/app/_layout.tsx",
		"apps/expo/app/(onboarding)/welcome.tsx",
		"apps/expo/app/(auth)/sign-in.tsx",
		"apps/expo/app/paywall.tsx",
		"apps/expo/app/(tabs)/settings.tsx",
		"apps/expo/assets/icon.png",
	]) {
		assert.ok(existsSync(join(root, f)), `${f} missing`);
	}
	const cfg = readFileSync(join(root, "apps/expo/app.config.ts"), "utf8");
	assert.ok(!cfg.includes("__APP_NAME"), "placeholder left in app.config.ts");
	assert.match(cfg, /com\.example\.myapp/, "bundle id not derived from the app name");
});

test("consumer stays a single SSR app when no platforms are passed", () => {
	const dir = mkdtempSync(join(tmpdir(), "cp-consumer-web-"));
	const res = runScaffold({ name: "myapp", template: "consumer", cwd: dir });
	assert.equal(res.status, 0, `expected exit 0, got ${res.status}\n${res.stderr}`);
	const root = join(dir, "myapp");
	assert.ok(existsSync(join(root, "app.ts")), "app.ts missing");
	assert.ok(!existsSync(join(root, "apps")), "unified scaffold must not create apps/");
});

test("consumer --platforms ios,expo scaffolds the native apps on the shared backend", () => {
	const dir = mkdtempSync(join(tmpdir(), "cp-consumer-native-"));
	const res = runScaffold({ name: "myapp", template: "consumer", cwd: dir, platforms: "ios,expo" });
	assert.equal(res.status, 0, `expected exit 0, got ${res.status}\n${res.stderr}`);
	const root = join(dir, "myapp");
	for (const f of [
		"package.json",
		"apps/api/app.ts",
		"apps/api/functions/createPost.ts",
		"apps/api/functions/seedDemo.ts",
		"apps/api/lib/seed.ts",
		"apps/ios/project.yml",
		"apps/ios/Package.swift",
		"apps/ios/Sources/Myapp",
		"apps/expo/App.tsx",
		"apps/expo/package.json",
	]) {
		assert.ok(existsSync(join(root, f)), `${f} missing`);
	}
	assert.ok(!existsSync(join(root, "app.ts")), "native scaffold must not also land the unified app");
	for (const f of ["apps/ios/project.yml", "apps/expo/app.json", "apps/api/package.json"]) {
		const body = readFileSync(join(root, f), "utf8");
		assert.ok(!body.includes("__APP_NAME"), `placeholder left in ${f}`);
		assert.ok(!body.includes("__PYLON_VERSION"), `version placeholder left in ${f}`);
	}
});

test("consumer with only non-native platforms stays the single SSR app", () => {
	for (const platforms of ["web", "mac"]) {
		const dir = mkdtempSync(join(tmpdir(), "cp-consumer-ignored-"));
		const res = runScaffold({ name: "myapp", template: "consumer", cwd: dir, platforms });
		assert.equal(res.status, 0, `--platforms ${platforms}: exit ${res.status}\n${res.stderr}`);
		assert.ok(existsSync(join(dir, "myapp", "app.ts")), `--platforms ${platforms}: app.ts missing`);
		assert.ok(!existsSync(join(dir, "myapp", "apps")), `--platforms ${platforms}: created apps/`);
	}
});

test("consumer rejects a platform that does not exist next to a native app", () => {
	const dir = mkdtempSync(join(tmpdir(), "cp-consumer-bad-"));
	const res = runScaffold({ name: "myapp", template: "consumer", cwd: dir, platforms: "web,ios" });
	assert.notEqual(res.status, 0, "expected a non-zero exit");
	assert.match(res.stderr, /unknown platform\(s\): web/);
});

test("the imessage template scaffolds the app, both transports, and the relay", () => {
	const dir = mkdtempSync(join(tmpdir(), "cp-imessage-"));
	const res = runScaffold({ name: "textbot", template: "imessage", cwd: dir });
	assert.equal(res.status, 0, `expected exit 0, got ${res.status}\n${res.stderr}`);
	const root = join(dir, "textbot");
	for (const f of [
		"package.json",
		"app.ts",
		".gitignore",
		"bunfig.toml",
		".env.example",
		"app/page.tsx",
		"app/login/page.tsx",
		"app/setup/page.tsx",
		"app/contacts/page.tsx",
		"functions/assistant.ts",
		"functions/sendblueWebhook.ts",
		"functions/relaySync.ts",
		"functions/processTurn.ts",
		"lib/transport.ts",
		"lib/sendblue.ts",
		"lib/relay-protocol.ts",
		"lib/gate.ts",
		"relay/main.ts",
		"relay/chatdb.ts",
		"relay/applescript.ts",
		"relay/.env.example",
		"tests/applescript.test.ts",
		"tests/chatdb.test.ts",
	]) {
		assert.ok(existsSync(join(root, f)), `${f} missing`);
	}
	const pkg = JSON.parse(readFileSync(join(root, "package.json"), "utf8"));
	assert.equal(pkg.name, "textbot");
	assert.equal(pkg.scripts.relay, "bun relay/main.ts");
	for (const f of ["package.json", "app.ts"]) {
		const body = readFileSync(join(root, f), "utf8");
		assert.ok(!body.includes("__APP_NAME"), `placeholder left in ${f}`);
		assert.ok(!body.includes("__PYLON_VERSION"), `version placeholder left in ${f}`);
	}
	// No secrets ship in the template: every secret in the env examples is blank.
	for (const f of [".env.example", "relay/.env.example"]) {
		const env = readFileSync(join(root, f), "utf8");
		for (const key of ["SENDBLUE_API_SECRET", "SENDBLUE_WEBHOOK_SECRET", "RELAY_TOKEN", "PYLON_ADMIN_TOKEN"]) {
			const line = env.split("\n").find((l) => l.replace(/^#\s*/, "").startsWith(`${key}=`));
			if (line) assert.match(line, new RegExp(`${key}=$`), `${f} ships a value for ${key}`);
		}
	}
});

test("the imessage template is listed in --help", () => {
	const res = spawnSync(process.execPath, [CLI, "--help"], { encoding: "utf8" });
	assert.equal(res.status, 0);
	assert.match(res.stdout, /imessage/);
});

// npm 7+ consumes options that come before a `--` separator. These tests
// reproduce the environment npm gives the scaffolder in that case.
function runUnderNpm(args, npmConfig, cwd) {
	const env = { ...process.env, npm_config_user_agent: "npm/10.9.3 node/v22.0.0" };
	for (const key of Object.keys(env)) {
		if (/^npm_config_(template|platforms|owner_email|skip_install|skill|bun|pnpm|yarn|npm|help)$/.test(key)) {
			delete env[key];
		}
	}
	Object.assign(env, npmConfig);
	return spawnSync(process.execPath, [CLI, ...args], {
		cwd,
		env,
		encoding: "utf8",
		input: "",
		timeout: 30000,
	});
}

const templateOf = (root) =>
	existsSync(join(root, "app", "(marketing)")) ||
	readFileSync(join(root, "app.ts"), "utf8").includes("Organization")
		? "saas"
		: "other";

test("`npm create … my-app --template saas` without `--` still scaffolds saas", () => {
	const dir = mkdtempSync(join(tmpdir(), "cp-npm-swallow-"));
	const res = runUnderNpm(
		["myapp", "saas"],
		{
			npm_config_template: "true",
			npm_config_skip_install: "true",
			npm_config_skill: "",
			npm_config_bun: "true",
		},
		dir,
	);
	assert.equal(res.status, 0, res.stderr);
	assert.match(res.stdout, /Creating myapp \(saas\)/);
	assert.equal(templateOf(join(dir, "myapp")), "saas");
});

test("`--template=saas` consumed by npm scaffolds saas", () => {
	const dir = mkdtempSync(join(tmpdir(), "cp-npm-eq-"));
	const res = runUnderNpm(
		["myapp"],
		{ npm_config_template: "saas", npm_config_skip_install: "true", npm_config_skill: "" },
		dir,
	);
	assert.equal(res.status, 0, res.stderr);
	assert.match(res.stdout, /Creating myapp \(saas\)/);
});

test("an npm-consumed --owner-email is written to lib/team.ts", () => {
	for (const [label, env, positionals] of [
		["--owner-email=x", { npm_config_owner_email: "Sam@Acme.test" }, ["myapp"]],
		["--owner-email x", { npm_config_owner_email: "true" }, ["myapp", "Sam@Acme.test"]],
	]) {
		const dir = mkdtempSync(join(tmpdir(), "cp-npm-owner-"));
		const res = runUnderNpm(
			positionals,
			{ npm_config_template: "crm", npm_config_skip_install: "true", npm_config_skill: "", ...env },
			dir,
		);
		assert.equal(res.status, 0, `${label}: ${res.stderr}`);
		const team = readFileSync(join(dir, "myapp", "lib", "team.ts"), "utf8");
		assert.match(team, /"sam@acme\.test"/, label);
	}
});

test("npm-consumed --template and --platforms are both recovered", () => {
	const dir = mkdtempSync(join(tmpdir(), "cp-npm-two-"));
	const res = runUnderNpm(
		["myapp", "consumer", "ios,expo"],
		{
			npm_config_template: "true",
			npm_config_platforms: "true",
			npm_config_skip_install: "true",
			npm_config_skill: "",
		},
		dir,
	);
	assert.equal(res.status, 0, res.stderr);
	assert.ok(existsSync(join(dir, "myapp", "apps", "ios")), "apps/ios missing");
	assert.ok(existsSync(join(dir, "myapp", "apps", "expo")), "apps/expo missing");
});

test("an npm-consumed --template with an unknown value exits non-zero and creates nothing", () => {
	const dir = mkdtempSync(join(tmpdir(), "cp-npm-bad-"));
	const res = runUnderNpm(
		["myapp", "sass"],
		{ npm_config_template: "true", npm_config_skip_install: "true" },
		dir,
	);
	assert.equal(res.status, 1);
	assert.match(res.stderr, /npm consumed --template/);
	assert.deepEqual(readdirSync(dir), []);
});

test("an npm-consumed --template with two template names as arguments exits non-zero", () => {
	const dir = mkdtempSync(join(tmpdir(), "cp-npm-ambiguous-"));
	const res = runUnderNpm(
		["saas", "chat"],
		{ npm_config_template: "true", npm_config_skip_install: "true" },
		dir,
	);
	assert.equal(res.status, 1);
	assert.match(res.stderr, /more than one argument is a template value \(saas, chat\)/);
	assert.deepEqual(readdirSync(dir), []);
});

test("an extra positional argument exits non-zero and creates nothing", () => {
	const dir = mkdtempSync(join(tmpdir(), "cp-extra-"));
	const res = spawnSync(
		process.execPath,
		[CLI, "myapp", "saas", "--skip-install", "--no-skill"],
		{ cwd: dir, env: { ...process.env, npm_config_user_agent: "" }, encoding: "utf8", input: "" },
	);
	assert.equal(res.status, 1);
	assert.match(res.stderr, /unexpected argument\(s\): saas/);
	assert.deepEqual(readdirSync(dir), []);
});

test("a flag value before the project name is not taken as the name", () => {
	const dir = mkdtempSync(join(tmpdir(), "cp-order-"));
	const res = spawnSync(
		process.execPath,
		[CLI, "--template", "todo", "myapp", "--bun", "--skip-install", "--no-skill"],
		{ cwd: dir, env: { ...process.env, npm_config_user_agent: "" }, encoding: "utf8", input: "" },
	);
	assert.equal(res.status, 0, res.stderr);
	assert.match(res.stdout, /Creating myapp \(todo\)/);
});

test("a default scaffold adds the Pylon and design skills with no network, git, or prompt", () => {
	const dir = mkdtempSync(join(tmpdir(), "cp-default-skill-"));
	// An empty PATH hides npx and git, so only the bundled files can succeed.
	const res = spawnSync(process.execPath, [CLI, "myapp", "--bun", "--skip-install"], {
		cwd: dir,
		env: { PATH: "" },
		encoding: "utf8",
		input: "",
		timeout: 30000,
	});
	assert.equal(res.status, 0, res.stderr);
	const root = join(dir, "myapp");
	const canonical = readFileSync(
		resolve(HERE, "..", "..", "..", "skills", "pylon", "SKILL.md"),
		"utf8",
	);
	assert.equal(
		readFileSync(join(root, ".agents", "skills", "pylon", "SKILL.md"), "utf8"),
		canonical,
	);
	// Claude Code reads .claude/skills; the link resolves to the same file.
	assert.ok(lstatSync(join(root, ".claude", "skills", "pylon")).isSymbolicLink());
	assert.equal(
		readFileSync(join(root, ".claude", "skills", "pylon", "SKILL.md"), "utf8"),
		canonical,
	);
	assert.match(res.stdout, /Pylon skill and design skills added/);

	// Every design skill from the pinned copy, for both agent layouts, with
	// the upstream license.
	const bundled = resolve(HERE, "..", "design-skills");
	const { skills } = JSON.parse(readFileSync(join(bundled, "SOURCE.json"), "utf8"));
	for (const name of ["break-ui", "fix-layout-shift", "mobile-native", "review-animations", "emil-design-eng"]) {
		assert.ok(skills.includes(name), `SOURCE.json lists ${name}`);
	}
	for (const name of skills) {
		const want = readFileSync(join(bundled, name, "SKILL.md"), "utf8");
		assert.equal(readFileSync(join(root, ".agents", "skills", name, "SKILL.md"), "utf8"), want, name);
		assert.ok(lstatSync(join(root, ".claude", "skills", name)).isSymbolicLink(), name);
		assert.equal(readFileSync(join(root, ".claude", "skills", name, "SKILL.md"), "utf8"), want, name);
	}
	// Supporting files come along with the SKILL.md.
	assert.ok(existsSync(join(root, ".agents", "skills", "fix-layout-shift", "scripts", "shifts.cjs")));
	assert.match(
		readFileSync(join(root, ".agents", "skills", "LICENSE.emilkowalski-skills"), "utf8"),
		/MIT License[\s\S]*Emil Kowalski/,
	);
});

test("--skill is still accepted as a no-op", () => {
	const dir = mkdtempSync(join(tmpdir(), "cp-skill-flag-"));
	const res = spawnSync(process.execPath, [CLI, "myapp", "--bun", "--skip-install", "--skill"], {
		cwd: dir,
		env: { PATH: "" },
		encoding: "utf8",
		input: "",
		timeout: 30000,
	});
	assert.equal(res.status, 0, res.stderr);
	assert.ok(existsSync(join(dir, "myapp", ".agents", "skills", "pylon", "SKILL.md")));
	assert.ok(existsSync(join(dir, "myapp", ".agents", "skills", "emil-design-eng", "SKILL.md")));
});

test("the published package ships the design skills", () => {
	const pkg = JSON.parse(readFileSync(resolve(HERE, "..", "package.json"), "utf8"));
	assert.ok(pkg.files.includes("design-skills"));
});

test("--no-skill adds no skill", () => {
	const dir = mkdtempSync(join(tmpdir(), "cp-noskill-"));
	const res = spawnSync(
		process.execPath,
		[CLI, "myapp", "--template", "barebones", "--bun", "--skip-install", "--no-skill"],
		{ cwd: dir, env: { PATH: "" }, encoding: "utf8", input: "", timeout: 30000 },
	);
	assert.equal(res.status, 0, res.stderr);
	assert.ok(!existsSync(join(dir, "myapp", ".agents")));
	assert.ok(!existsSync(join(dir, "myapp", ".claude", "skills")));
	assert.doesNotMatch(res.stdout, /Pylon skill/);
});

// Templates put no colored text on a tinted background (pastel avatars,
// tinted status chips, tinted error boxes). A chip is neutral; a dot or a
// border carries the color. The check flags a tinted background (a 50-200
// shade, an opacity, a -soft token, or a non-gray hex) and a colored text on
// one element, with no variant prefix.
//
// It parses each file with the TypeScript compiler (installed at the repo
// root) and works out every value a class expression can have: a ternary
// gives both branches, `a && b` gives b or the falsy a, a template string is
// built in full. cn() and clsx() run the real clsx and tailwind-merge, as the
// templates' `cn` does, so a later class that overrides a color counts. A
// value the check cannot know adds no class. Every string, className value
// and cn()/clsx() call is checked.
const require = createRequire(import.meta.url);
const ts = require("typescript");
const { clsx } = require("clsx");
const { twMerge } = require("tailwind-merge");

const HUES = "red|orange|amber|yellow|lime|green|emerald|teal|cyan|sky|blue|indigo|violet|purple|fuchsia|pink|rose";
const STATUS = "brand|primary|accent|success|warning|warn|danger|destructive|error|info|ok|signal|stage-[a-z]+";
const TINTED_BG = new RegExp(
	`^bg-(?:(?:${HUES})-(?:50|100|200)(?:/\\d+)?|(?:${HUES})-\\d{3}/[\\d.\\[\\]]+|(?:${STATUS})(?:-soft|-subtle|-tint)?/[\\d.\\[\\]]+|(?:${STATUS})-(?:soft|subtle|tint))$`,
);
const COLORED_TEXT = new RegExp(
	`^text-(?:(?:${HUES})-\\d{3}|(?:${STATUS})(?:-foreground)?|\\[[^\\]]*var\\(--(?:${STATUS})[^\\]]*\\])(?:/\\d+)?$`,
);
const HEX = (prefix) => new RegExp(`^${prefix}-\\[#([0-9a-fA-F]{6})\\](?:/[\\d.\\[\\]]+)?$`);
const HEX_BG = HEX("bg");
const HEX_TEXT = HEX("text");

/** A hex color whose channels differ by 16 or more; gray is neutral. */
function chromaticHex(match) {
	if (!match) return false;
	const [r, g, b] = [0, 2, 4].map((i) => Number.parseInt(match[1].slice(i, i + 2), 16));
	return Math.max(r, g, b) - Math.min(r, g, b) >= 16;
}
const isTintedBg = (cls) => TINTED_BG.test(cls) || chromaticHex(HEX_BG.exec(cls));
const isColoredText = (cls) => COLORED_TEXT.test(cls) || chromaticHex(HEX_TEXT.exec(cls));

// A value the check cannot know. In a string it becomes UNKNOWN_TEXT, and a
// class that holds it is dropped.
const UNKNOWN = Symbol("unknown");
const UNKNOWN_TEXT = "\u0000";
function stateOf(text) {
	const classes = text.split(/\s+/).filter((c) => c && !c.includes(UNKNOWN_TEXT));
	return { bg: classes.find(isTintedBg) ?? null, text: classes.find(isColoredText) ?? null };
}

const isClassCall = (node) =>
	ts.isCallExpression(node) && ts.isIdentifier(node.expression) && /^(cn|clsx)$/.test(node.expression.text);

const MAX_VALUES = 4096;
const valueKey = (v) =>
	JSON.stringify(v, (_k, x) => (x === UNKNOWN ? "\u0000unknown" : x === undefined ? "\u0000undefined" : x));
/** A deduplicated value list that fails the test past MAX_VALUES entries. */
function valueSet(node) {
	const seen = new Map();
	return {
		add(v) {
			const k = valueKey(v);
			if (seen.has(k)) return;
			seen.set(k, v);
			if (seen.size > MAX_VALUES) {
				throw new Error(`class expression too complex for the color check: ${node.getText()}`);
			}
		},
		values: () => [...seen.values()],
	};
}
/** f applied to every combination of one value from each list. */
function combine(lists, f, node) {
	let partial = [[]];
	for (const list of lists) {
		const next = valueSet(node);
		for (const p of partial) for (const v of list) next.add([...p, v]);
		partial = next.values();
	}
	const out = valueSet(node);
	for (const p of partial) out.add(f(p));
	return out.values();
}
/**
 * Folds one value from each list into an accumulator, step by step, keeping
 * only distinct partial results: a string built from many substitutions
 * stays as small as the number of different strings it can be.
 */
function fold(lists, init, step, node) {
	let acc = [init];
	for (const list of lists) {
		const next = valueSet(node);
		for (const a of acc) for (const v of list) next.add(step(a, v));
		acc = next.values();
	}
	return acc;
}
const union = (node, ...lists) => {
	const out = valueSet(node);
	for (const list of lists) for (const v of list) out.add(v);
	return out.values();
};

/** A value as a template string inserts it. */
function toText(v) {
	if (v === UNKNOWN) return UNKNOWN_TEXT;
	if (Array.isArray(v)) return v.map((x) => (x == null ? "" : toText(x))).join(",");
	if (v !== null && typeof v === "object") return "[object Object]";
	return String(v);
}
/** A value as clsx reads it: the unknown value becomes one unknown class. */
function toClassInput(v) {
	if (v === UNKNOWN) return UNKNOWN_TEXT;
	if (Array.isArray(v)) return v.map(toClassInput);
	return v;
}
/** The truthiness of a value, or null when it is not known. */
const truthy = (v) => (v === UNKNOWN ? null : Boolean(v));

/** Every value `node` can evaluate to, as far as the check can tell. */
function valuesOf(node) {
	if (ts.isStringLiteral(node) || ts.isNoSubstitutionTemplateLiteral(node)) return [node.text];
	if (ts.isNumericLiteral(node)) return [Number(node.text)];
	if (node.kind === ts.SyntaxKind.TrueKeyword) return [true];
	if (node.kind === ts.SyntaxKind.FalseKeyword) return [false];
	if (node.kind === ts.SyntaxKind.NullKeyword) return [null];
	if (ts.isIdentifier(node) && node.text === "undefined") return [undefined];
	if (
		ts.isParenthesizedExpression(node) ||
		ts.isAsExpression(node) ||
		ts.isNonNullExpression(node) ||
		ts.isSatisfiesExpression(node) ||
		ts.isJsxExpression(node)
	) {
		return node.expression ? valuesOf(node.expression) : [undefined];
	}
	if (ts.isConditionalExpression(node)) return union(node, valuesOf(node.whenTrue), valuesOf(node.whenFalse));
	if (ts.isPrefixUnaryExpression(node) && node.operator === ts.SyntaxKind.ExclamationToken) {
		return union(node, valuesOf(node.operand).map((v) => (truthy(v) === null ? UNKNOWN : !v)));
	}
	if (ts.isBinaryExpression(node)) {
		const op = node.operatorToken.kind;
		const logical = {
			[ts.SyntaxKind.AmpersandAmpersandToken]: (v) => truthy(v) !== false,
			[ts.SyntaxKind.BarBarToken]: (v) => truthy(v) !== true,
			[ts.SyntaxKind.QuestionQuestionToken]: (v) => v == null || v === UNKNOWN,
		}[op];
		if (logical) {
			// The left value when it decides the result, the right one otherwise.
			const left = valuesOf(node.left);
			const kept = left.filter((v) => v === UNKNOWN || !logical(v) || truthy(v) === null);
			const right = left.some(logical) ? valuesOf(node.right) : [];
			return union(node, kept, right);
		}
		if (
			[
				ts.SyntaxKind.LessThanToken,
				ts.SyntaxKind.GreaterThanToken,
				ts.SyntaxKind.LessThanEqualsToken,
				ts.SyntaxKind.GreaterThanEqualsToken,
				ts.SyntaxKind.EqualsEqualsToken,
				ts.SyntaxKind.EqualsEqualsEqualsToken,
				ts.SyntaxKind.ExclamationEqualsToken,
				ts.SyntaxKind.ExclamationEqualsEqualsToken,
				ts.SyntaxKind.InstanceOfKeyword,
				ts.SyntaxKind.InKeyword,
			].includes(op)
		) {
			return [true, false];
		}
		if (op === ts.SyntaxKind.PlusToken) {
			return fold([valuesOf(node.left), valuesOf(node.right)], "", (a, v) => a + toText(v), node);
		}
	}
	if (ts.isTemplateExpression(node)) {
		const parts = [];
		for (const span of node.templateSpans) parts.push(valuesOf(span.expression), [span.literal.text]);
		return fold(parts, node.head.text, (a, v) => a + toText(v), node);
	}
	if (ts.isArrayLiteralExpression(node)) {
		if (node.elements.some(ts.isSpreadElement)) return [UNKNOWN];
		return combine(node.elements.map(valuesOf), (vs) => vs, node);
	}
	if (ts.isObjectLiteralExpression(node)) {
		const props = node.properties;
		if (!props.every((p) => ts.isPropertyAssignment(p) && (ts.isStringLiteral(p.name) || ts.isIdentifier(p.name)))) {
			return [UNKNOWN];
		}
		// An unknown property value may be either truthy or falsy.
		const lists = props.map((p) => valuesOf(p.initializer).flatMap((v) => (v === UNKNOWN ? [true, false] : [v])));
		return combine(lists, (vs) => Object.fromEntries(props.map((p, i) => [p.name.text, vs[i]])), node);
	}
	if (isClassCall(node)) {
		// clsx(a, b, c) is clsx(clsx(a, b), c), so the arguments fold.
		const classes = fold(node.arguments.map(valuesOf), "", (a, v) => clsx(a, toClassInput(v)), node);
		return node.expression.text === "cn" ? union(node, classes.map((c) => twMerge(c))) : classes;
	}
	return [UNKNOWN];
}

function tintedChips(src, fileName = "x.tsx") {
	// The extension picks the grammar: `<T>(x: T) => x` is a generic in .ts
	// and an element in .tsx.
	const kind = fileName.endsWith(".tsx") ? ts.ScriptKind.TSX : ts.ScriptKind.TS;
	const file = ts.createSourceFile(fileName, src, ts.ScriptTarget.Latest, true, kind);
	const found = [];
	const check = (node, values) => {
		for (const v of values) {
			if (typeof v !== "string") continue;
			const st = stateOf(v);
			if (st.bg !== null && st.text !== null) {
				const line = file.getLineAndCharacterOfPosition(node.getStart()).line + 1;
				found.push({ line, bg: st.bg, text: st.text });
				return;
			}
		}
	};
	const visit = (node) => {
		if (
			ts.isStringLiteral(node) ||
			ts.isNoSubstitutionTemplateLiteral(node) ||
			ts.isTemplateExpression(node) ||
			isClassCall(node)
		) {
			// Every string on its own, class maps included.
			check(node, valuesOf(node));
		} else if (ts.isJsxAttribute(node) && node.name.getText(file) === "className" && node.initializer) {
			check(node, valuesOf(node.initializer));
		}
		ts.forEachChild(node, visit);
	};
	visit(file);
	return found;
}

function sourceFiles(dir) {
	const out = [];
	for (const entry of readdirSync(dir, { withFileTypes: true })) {
		if (entry.name === "node_modules") continue;
		const path = join(dir, entry.name);
		if (entry.isDirectory()) out.push(...sourceFiles(path));
		else if (/\.(tsx|ts)$/.test(entry.name)) out.push(path);
	}
	return out;
}

test("no template puts colored text on a tinted background", () => {
	const templates = resolve(HERE, "..", "templates");
	const found = [];
	for (const file of sourceFiles(templates)) {
		for (const { line, bg, text } of tintedChips(readFileSync(file, "utf8"), file)) {
			found.push(`${file.slice(templates.length + 1)}:${line} ${bg} ${text}`);
		}
	}
	assert.deepEqual([...new Set(found)], []);
});

test("the tinted-chip check catches the patterns it is for", () => {
	for (const src of [
		`<span className="bg-violet-100 text-violet-700" />`,
		`const TONES = ["bg-indigo-500/15 text-indigo-500"];`,
		`<p className="bg-destructive/10 text-destructive" />`,
		`<i className="bg-brand-soft text-brand" />`,
		`<b className="bg-success/14 text-success-foreground" />`,
		`<b className="bg-[#e0e7ff] text-indigo-800" />`,
		`<b className="bg-brand/20 text-[#f3b58c]" />`,
		`const S = { pending: "bg-stage-proposal/12 text-[color-mix(in_oklab,var(--stage-proposal)_80%,black)]" };`,
		// Split across the arguments of one class expression.
		`<span className={cn("rounded px-2", "bg-red-100", ok && "text-red-700")} />`,
		`<span className={\`px-2 \${on ? "bg-amber-50" : ""} text-amber-800\`} />`,
		`<span className={"rounded " + (warn ? "bg-amber-50 text-amber-800" : "bg-white")} />`,
		`<span className={clsx({ "bg-rose-100": a }, "text-rose-700")} />`,
		// A class map value with an interpolation.
		"const S = { open: `bg-red-100 text-red-700 ${pad}` };",
		// Nine binary arguments before the colored text: no combination is dropped.
		`<span className={cn(a ? "px-1" : "bg-red-100", b && "p1", c && "p2", d && "p3", e && "p4", f && "p5", g && "p6", h && "p7", i && "p8", "text-red-700")} />`,
		// A substitution with spaces around it keeps the classes on each side.
		"const S = { open: `bg-red-100 ${on ? \"ring-1\" : \"\"} text-red-700` };",
		// A class from a cn() call inside a substitution.
		"const S = { open: `bg-red-100 ${cn(\"text-red-700\")}` };",
		"const S = { open: `bg-red-100 ${\"text-\" + \"red-700\"}` };",
		"const S = { open: `bg-red-100 ${clsx(active && [\"text-red-700\"])}` };",
		'const S = { open: `bg-red-100 text-${(active ? "x" : "") && "dark:"}red-700` };',
		// A URL in JSX text is text, not a comment.
		`<p>https://example.org <span className="bg-red-100 text-red-700" /></p>`,
	]) {
		assert.equal(tintedChips(src).length > 0, true, src);
	}
	// In a .ts file `<T>(x: T) => x` is a generic, not an unclosed element that
	// would swallow the rest of the file as JSX text.
	assert.equal(
		tintedChips('const id = <T,>(x: T) => x;\nconst id2 = <T>(x: T) => x;\nconst C = "bg-red-100 text-red-700";', "x.ts").length,
		1,
	);
	for (const src of [
		`<span className="bg-zinc-100 text-zinc-600" />`,
		`<span className="bg-muted text-muted-foreground" />`,
		`<span className="bg-foreground/[0.06] text-foreground/80" />`,
		`<p className="border border-red-200 bg-white text-red-700" />`,
		`<p className="bg-[#ffffff] text-red-700" />`,
		`<p className="bg-[#f4f4f5] text-red-700" />`,
		`<p className="bg-sky-100 text-[#ffffff]/80" />`,
		`<b className="bg-primary text-primary-foreground" />`,
		`<span className={cn("bg-muted", dot)}><span className="bg-green-500" /></span>`,
		// A class glued to a substitution is a different class.
		'const S = { open: `bg-red-100 ${active ? "hover:" : "focus:"}text-red-700` };',
		"const S = { open: `bg-red-100 ${variant}text-red-700` };",
		// A false `&&` inserts "false": text-falsered-700 or text-dark:red-700.
		'const S = { open: `bg-red-100 text-${(x > 0) && "dark:"}red-700` };',
		// Many substitutions with few distinct results stay under the limit.
		"const S = `bg-red-100 ${a ? \"p\" : \"\"}${b ? \"p\" : \"\"}${c ? \"p\" : \"\"}${d ? \"p\" : \"\"}${e ? \"p\" : \"\"}${f ? \"p\" : \"\"}${g ? \"p\" : \"\"}${h ? \"p\" : \"\"}${i ? \"p\" : \"\"}${j ? \"p\" : \"\"}${k ? \"p\" : \"\"}${l ? \"p\" : \"\"}${m ? \"p\" : \"\"}`;",
		// tailwind-merge in cn() drops the earlier text color.
		'const S = { open: `bg-red-100 ${cn("text-red-700", "text-zinc-700")}` };',
		// A property known to be false is never emitted.
		'const S = { open: `bg-red-100 ${clsx({ "text-red-700": false })}` };',
		// The two branches of a ternary never apply together.
		`<span className={ok ? "bg-red-100" : "text-red-700"} />`,
		`<span className={cn(ok ? "bg-red-100 text-zinc-700" : "bg-white text-red-700")} />`,
	]) {
		assert.deepEqual(tintedChips(src), [], src);
	}
});

// Every template with a frontend ships the same UI base: the shadcn kit on
// ui-sdk from `templates/_ui`, copied in at scaffold time, the
// `/internal/design` and `/internal/components` reference pages, and screens
// built from kit components. These tests check the scaffolded tree.
const TEMPLATES_DIR = resolve(HERE, "..", "templates");
const KIT_DIR = join(TEMPLATES_DIR, "_ui");
const FRONTEND_TEMPLATES = readdirSync(TEMPLATES_DIR).filter(
	(name) =>
		existsSync(join(TEMPLATES_DIR, name, "app.ts")) &&
		existsSync(join(TEMPLATES_DIR, name, "app", "layout.tsx")),
);

/** Every file under `dir`, as `/`-separated paths relative to it (also on
 *  Windows, so they compare with paths written in docs and code). Symlinks
 *  are skipped: `.claude/skills/*` link to `.agents/skills/*`, which is
 *  walked on its own. */
function filesUnder(dir, base = dir) {
	if (!existsSync(dir)) return [];
	return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
		const path = join(dir, entry.name);
		if (entry.isSymbolicLink()) return [];
		if (entry.isDirectory()) return entry.name === "node_modules" ? [] : filesUnder(path, base);
		return [relative(base, path).split(sep).join("/")];
	});
}

const KIT_UI = filesUnder(join(KIT_DIR, "components", "ui"));

test("there are frontend templates to check", () => {
	assert.ok(FRONTEND_TEMPLATES.length >= 20, `found ${FRONTEND_TEMPLATES.length}`);
	assert.ok(KIT_UI.length >= 50, `the kit has ${KIT_UI.length} components`);
});

test("templates do not keep their own copy of the kit", () => {
	const own = FRONTEND_TEMPLATES.filter(
		(name) =>
			existsSync(join(TEMPLATES_DIR, name, "components", "ui")) ||
			existsSync(join(TEMPLATES_DIR, name, "components.json")),
	);
	assert.deepEqual(own, [], "edit templates/_ui instead");
});

test("the kit is not copied into a template with no web frontend", () => {
	const cwd = mkdtempSync(join(tmpdir(), "create-pylon-kit-"));
	const res = runScaffold({ name: "app", template: "mobile", cwd });
	assert.equal(res.status, 0, res.stderr);
	assert.ok(!existsSync(join(cwd, "app", "components.json")));
});

const SCAFFOLD_ROOT = mkdtempSync(join(tmpdir(), "create-pylon-ui-"));

for (const name of FRONTEND_TEMPLATES) {
	const root = join(SCAFFOLD_ROOT, name);
	const read = (...parts) => readFileSync(join(root, ...parts), "utf8");
	const sources = () => {
		assert.ok(existsSync(join(root, "package.json")), "the scaffold step did not run");
		return filesUnder(root).filter((file) => /\.(tsx?|css)$/.test(file) && !file.startsWith("components/ui/"));
	};

	test(`${name}: scaffolds`, () => {
		const res = runScaffold({
			name,
			template: name,
			cwd: SCAFFOLD_ROOT,
			ownerEmail: "owner@team.test",
		});
		assert.equal(res.status, 0, res.stderr);
	});

	test(`${name}: has the kit, unchanged, and its dependencies`, () => {
		for (const file of KIT_UI) {
			assert.equal(
				read("components", "ui", file),
				readFileSync(join(KIT_DIR, "components", "ui", file), "utf8"),
				`components/ui/${file} differs from the kit`,
			);
		}
		const config = JSON.parse(read("components.json"));
		assert.equal(config.style, "ui-sdk-nova");
		const pkg = JSON.parse(read("package.json"));
		const deps = { ...pkg.dependencies, ...pkg.devDependencies };
		for (const dep of ["@ui-sdk/react", "@ui-sdk/core", "cn", "class-variance-authority", "lucide-react", "recharts", "tw-animate-css", "shadcn"]) {
			assert.ok(deps[dep], `missing ${dep}`);
		}
		const other = Object.keys(deps).filter(
			(dep) =>
				dep === "radix-ui" ||
				dep.startsWith("@radix-ui/") ||
				dep.startsWith("@base-ui") ||
				dep === "clsx" ||
				dep === "tailwind-merge",
		);
		assert.deepEqual(other, [], "the kit covers these");
		assert.equal(JSON.parse(read("tsconfig.json")).compilerOptions.jsx, "react-jsx");
		const css = read("app", "globals.css");
		assert.match(
			css,
			/@layer ui-sdk;[\s\S]*@import "tailwindcss";[\s\S]*@import "tw-animate-css";[\s\S]*@import "shadcn\/tailwind.css";/,
		);
		for (const token of ["sidebar", "sidebar-accent", "chart-1", "chart-5"]) {
			assert.match(css, new RegExp(`--color-${token}:`), `globals.css maps no --color-${token}`);
		}
	});

	test(`${name}: screens use the kit, not ui-sdk or native controls`, () => {
		const problems = [];
		for (const file of sources()) {
			const src = read(file);
			if (/from "@ui-sdk\//.test(src)) problems.push(`${file}: imports ui-sdk; use components/ui`);
			if (/\bwindow\.confirm\(|\bconfirm\(/.test(src)) problems.push(`${file}: confirm(); use AlertDialog`);
			if (/\b(alert|prompt)\(["'`]/.test(src)) problems.push(`${file}: alert()/prompt()`);
			if (/<select[\s>]/.test(src)) problems.push(`${file}: <select>; use Select or NativeSelect`);
			if (/<(button|input|textarea)[\s>]/.test(src) && !file.startsWith("app/internal/"))
				problems.push(`${file}: raw <button>/<input>/<textarea>; use Button, Input, Textarea`);
		}
		assert.deepEqual(problems, []);
	});

	test(`${name}: no placeholder is left`, () => {
		assert.ok(existsSync(join(root, "package.json")), "the scaffold step did not run");
		// The keys of `SUBS` in bin/create-pylon.js. A wider pattern matches
		// real names in shipped docs, such as `__PYLON_DATA__` in the skill.
		const placeholder = /__(APP_NAME(_KEBAB|_SNAKE|_PASCAL)?|PYLON_VERSION|WORKSPACE_DEP|RUN_DEV|OWNER_EMAIL)__/;
		const left = filesUnder(root).filter((file) => placeholder.test(read(file)));
		assert.deepEqual(left, []);
	});

	test(`${name}: ships the internal design and components pages`, () => {
		for (const file of [
			["app", "internal", "layout.tsx"],
			["app", "internal", "sections.ts"],
			["app", "internal", "design", "page.tsx"],
			["app", "internal", "design", "sections.ts"],
			["app", "internal", "components", "page.tsx"],
		]) {
			assert.ok(existsSync(join(root, ...file)), `missing ${file.join("/")}`);
		}
		const layout = read("app", "internal", "layout.tsx");
		assert.match(layout, /<Sidebar\b/);
		assert.match(layout, /\/internal\/design/);
		assert.match(layout, /\/internal\/components/);
		assert.match(read("app", "robots.ts"), /"\/internal\/"|disallow: "\/"/);
	});

	test(`${name}: the gallery shows every component in components/ui`, () => {
		const galleryDir = join(root, "app", "internal", "components");
		const gallery = filesUnder(galleryDir)
			.map((file) => readFileSync(join(galleryDir, file), "utf8"))
			.join("\n");
		const sections = read("app", "internal", "sections.ts");
		const missing = KIT_UI.filter((file) => file.endsWith(".tsx"))
			.map((file) => file.replace(/\.tsx$/, ""))
			.filter((component) => !gallery.includes(`"@/components/ui/${component}"`));
		assert.deepEqual(missing, [], "components with no Showcase");
		for (const [, id] of gallery.matchAll(/<Showcase\s+id="([^"]+)"/g)) {
			assert.ok(sections.includes(`id: "${id}"`), `sections.ts has no entry for "${id}"`);
		}
	});

	test(`${name}: every color token is on the design page`, () => {
		const css = read("app", "globals.css");
		const page = read("app", "internal", "design", "page.tsx");
		const missing = [...css.matchAll(/--color-([a-z0-9-]+)\s*:/g)]
			.map(([, token]) => token)
			.filter((token) => !token.endsWith("-foreground"))
			.filter((token) => !page.includes(`"bg-${token}"`));
		assert.deepEqual([...new Set(missing)], []);
	});
}

test("generated iOS consumer sends upload credentials only to the API origin", { skip: process.platform !== "darwin" }, () => {
	const dir = mkdtempSync(join(tmpdir(), "pylon-media-test-"));
	const app = runScaffold({ name: "media", template: "consumer", platforms: "ios", cwd: dir });
	assert.equal(app.status, 0, app.stderr);
	const binary = join(dir, "media-test");
	const source = join(dir, "media/apps/ios/Sources/Media/MediaUpload.swift");
	const build = spawnSync("swiftc", [source, join(HERE, "MediaUploadTest.swift"), "-o", binary], { encoding: "utf8" });
	assert.equal(build.status, 0, build.stderr);
	const run = spawnSync(binary, [], { encoding: "utf8" });
	assert.equal(run.status, 0, run.stderr);
});

/**
 * The waitlist files that hold demo code: the demo modules (a file in `lib/`
 * or `functions/` with "demo" in its name, and any file that re-exports from
 * one), every file that imports one, and every file that calls the
 * `seedDemo` function by name. Read with the TypeScript parser, so comments
 * do not count and any quote style does. Imports resolve with TypeScript's
 * module resolver and the template's tsconfig, so `lib` and `lib/index.ts`
 * stay two modules and `.js` names its `.ts` source. A module re-exports a
 * demo module with `export … from`, or by exporting a name it imported from
 * one.
 */
function waitlistDemoFiles(rootDir) {
	const root = realpathSync(rootDir);
	const sources = filesUnder(root).filter((file) => /\.tsx?$/.test(file));
	const configPath = join(root, "tsconfig.json");
	const options = existsSync(configPath)
		? ts.parseJsonConfigFileContent(ts.readConfigFile(configPath, ts.sys.readFile).config, ts.sys, root).options
		: {
				module: ts.ModuleKind.ESNext,
				moduleResolution: ts.ModuleResolutionKind.Bundler,
				baseUrl: root,
				paths: { "@/*": ["./*"] },
			};
	const resolveImport = (from, spec) => {
		const resolved = ts.resolveModuleName(spec, join(root, from), options, ts.sys).resolvedModule;
		if (!resolved || resolved.isExternalLibraryImport) return null;
		const file = relative(root, realpathSync(resolved.resolvedFileName)).split(sep).join("/");
		return file.startsWith("../") ? null : file;
	};
	const literalOf = (node) =>
		(ts.isImportDeclaration(node) || ts.isExportDeclaration(node)) &&
		node.moduleSpecifier &&
		ts.isStringLiteral(node.moduleSpecifier)
			? node.moduleSpecifier.text
			: ts.isCallExpression(node) &&
				  node.expression.kind === ts.SyntaxKind.ImportKeyword &&
				  node.arguments[0] &&
				  ts.isStringLiteralLike(node.arguments[0])
				? node.arguments[0].text
				: null;
	const parsed = sources.map((file) => {
		const src = readFileSync(join(root, file), "utf8");
		const kind = file.endsWith(".tsx") ? ts.ScriptKind.TSX : ts.ScriptKind.TS;
		const sf = ts.createSourceFile(file, src, ts.ScriptTarget.Latest, true, kind);
		const imports = [];
		const reexports = [];
		// Local name -> the module it was imported from.
		const importedFrom = new Map();
		// Local names this module exports without `from`.
		const exportedLocals = [];
		let callsSeedDemo = false;
		const visit = (node) => {
			const literal = literalOf(node);
			const target = literal === null ? null : resolveImport(file, literal);
			if (target !== null) {
				imports.push(target);
				if (ts.isExportDeclaration(node)) reexports.push(target);
				const clause = ts.isImportDeclaration(node) ? node.importClause : undefined;
				if (clause) {
					if (clause.name) importedFrom.set(clause.name.text, target);
					const bindings = clause.namedBindings;
					if (bindings && ts.isNamespaceImport(bindings)) importedFrom.set(bindings.name.text, target);
					if (bindings && ts.isNamedImports(bindings)) {
						for (const element of bindings.elements) importedFrom.set(element.name.text, target);
					}
				}
			}
			if (ts.isExportDeclaration(node) && !node.moduleSpecifier && node.exportClause && ts.isNamedExports(node.exportClause)) {
				for (const element of node.exportClause.elements) exportedLocals.push((element.propertyName ?? element.name).text);
			}
			if (ts.isExportAssignment(node) && ts.isIdentifier(node.expression)) exportedLocals.push(node.expression.text);
			// callFn("seedDemo", ...) and the like.
			if (ts.isCallExpression(node) && node.arguments.some((a) => ts.isStringLiteralLike(a) && a.text === "seedDemo")) {
				callsSeedDemo = true;
			}
			ts.forEachChild(node, visit);
		};
		visit(sf);
		for (const local of exportedLocals) {
			if (importedFrom.has(local)) reexports.push(importedFrom.get(local));
		}
		return { file, imports, reexports, callsSeedDemo };
	});
	// A demo module is a file under lib/ or functions/ with "demo" in its
	// name, or the index file of a directory there with "demo" in its name.
	const demoModules = new Set(
		sources.filter((file) => /^(lib|functions)\/(?:[^/]*demo[^/]*\.tsx?|[^/]*demo[^/]*\/index\.tsx?)$/i.test(file)),
	);
	// A barrel that re-exports a demo module is a demo module too, to any depth.
	for (let grew = true; grew; ) {
		grew = false;
		for (const p of parsed) {
			if (!demoModules.has(p.file) && p.reexports.some((t) => demoModules.has(t))) {
				demoModules.add(p.file);
				grew = true;
			}
		}
	}
	return parsed
		.filter((p) => demoModules.has(p.file) || p.callsSeedDemo || p.imports.some((t) => demoModules.has(t)))
		.map((p) => p.file);
}

/** The inline-code file paths in the ordered-list steps of the README's
 *  "Demo data" section, read with a Markdown parser. Text outside the steps
 *  and HTML comments do not count; a step may wrap across lines. */
function waitlistCleanupSteps(readme) {
	const tree = fromMarkdown(readme);
	const named = new Set();
	const collect = (node) => {
		if (node.type === "inlineCode" && /^[^\s]+\.tsx?$/.test(node.value)) named.add(node.value);
		for (const child of node.children ?? []) collect(child);
	};
	let inSection = false;
	for (const node of tree.children) {
		if (node.type === "heading" && node.depth <= 2) {
			inSection = node.depth === 2 && node.children.map((c) => c.value ?? "").join("") === "Demo data";
		} else if (inSection && node.type === "list" && node.ordered) {
			collect(node);
		}
	}
	return named;
}

test("waitlist: the README's demo cleanup steps name every file with demo code", () => {
	const root = join(TEMPLATES_DIR, "waitlist");
	const named = waitlistCleanupSteps(readFileSync(join(root, "README.md"), "utf8"));
	const files = waitlistDemoFiles(root);
	assert.ok(files.length >= 4, `found ${files.join(", ")}`);
	const missing = files.filter((file) => !named.has(file));
	assert.deepEqual(missing, [], "the README cleanup leaves these files sending or testing the seed request");
});

test("waitlist demo checks: only the numbered steps count, and any import style is found", () => {
	const readme = [
		"## Demo data",
		"Demo rows come from `functions/seedDemo.ts` and `lib/demo.ts`.",
		"",
		"1. Delete `lib/seed-demo.ts` and",
		"   `tests/demo.test.ts`.",
		"2. In `app/page.tsx`, delete the call.",
		"<!--",
		"3. In `app/hidden.tsx`, delete the call.",
		"-->",
		"",
		"## Next",
		"1. `lib/other.ts`",
	].join("\n");
	assert.deepEqual([...waitlistCleanupSteps(readme)].sort(), ["app/page.tsx", "lib/seed-demo.ts", "tests/demo.test.ts"]);

	const root = mkdtempSync(join(tmpdir(), "waitlist-demo-"));
	const write = (file, text) => {
		mkdirSync(dirname(join(root, file)), { recursive: true });
		writeFileSync(join(root, file), text);
	};
	write("lib/demo.ts", "export const demoSignups = [];\n");
	write("lib/seed-demo.ts", "export function requestDemoSignups() {}\n");
	write("lib/index.ts", 'export { requestDemoSignups } from "./seed-demo";\n');
	write("app/single.tsx", "import { demoSignups } from '../lib/demo';\nexport const n = demoSignups.length;\n");
	write("app/alias.tsx", 'import { demoSignups } from "@/lib/demo";\nexport const n = demoSignups;\n');
	write("app/js-ext.tsx", 'import { demoSignups } from "../lib/demo.js";\nexport const n = demoSignups;\n');
	write("app/barrel.tsx", 'import { requestDemoSignups } from "../lib";\nrequestDemoSignups();\n');
	write("lib/helpers/index.ts", 'import { requestDemoSignups } from "../seed-demo";\nexport { requestDemoSignups };\n');
	write("app/barrel2.tsx", 'import { requestDemoSignups } from "../lib/helpers";\nrequestDemoSignups();\n');
	// `../shared` is shared.ts, not shared/index.ts, which re-exports the demo.
	write("shared.ts", "export const other = 1;\n");
	write("shared/index.ts", 'export * from "../lib/demo";\n');
	write("app/shared-user.tsx", 'import { other } from "../shared";\nexport const n = other;\n');
	write("lib/sample-demo/index.ts", "export const sampleRows = [];\n");
	write("app/dir.tsx", 'import { sampleRows } from "../lib/sample-demo";\nexport const n = sampleRows;\n');
	write("app/call.ts", 'declare const callFn: (n: string) => void;\ncallFn("seedDemo");\n');
	write("app/comment.ts", "// seedDemo lib/demo\nexport const x = 1;\n");
	assert.deepEqual(waitlistDemoFiles(root).sort(), [
		"app/alias.tsx",
		"app/barrel.tsx",
		"app/barrel2.tsx",
		"app/call.ts",
		"app/dir.tsx",
		"app/js-ext.tsx",
		"app/single.tsx",
		"lib/demo.ts",
		"lib/helpers/index.ts",
		"lib/index.ts",
		"lib/sample-demo/index.ts",
		"lib/seed-demo.ts",
		"shared/index.ts",
	]);
});
