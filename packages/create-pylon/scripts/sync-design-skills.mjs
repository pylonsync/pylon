#!/usr/bin/env node
/**
 * Copy Emil Kowalski's design skills (github.com/emilkowalski/skills, MIT)
 * into packages/create-pylon/design-skills at a pinned commit.
 *
 *   node packages/create-pylon/scripts/sync-design-skills.mjs [ref]
 *
 * `create-pylon --skill` installs these when the skills CLI cannot run (no
 * TTY, no git, no network). With no ref, the script uses the commit in
 * design-skills/SOURCE.json. Pass a branch or sha to move the pin.
 *
 * Files that are no longer upstream are listed, not deleted. Remove them by
 * hand and commit the change with the new pin.
 */
import { spawnSync } from "node:child_process";
import {
	copyFileSync,
	existsSync,
	lstatSync,
	mkdirSync,
	mkdtempSync,
	readdirSync,
	readFileSync,
	writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const DEST = resolve(HERE, "..", "design-skills");
const REPO = "https://github.com/emilkowalski/skills.git";
const SOURCE_FILE = join(DEST, "SOURCE.json");

const pinned = existsSync(SOURCE_FILE)
	? JSON.parse(readFileSync(SOURCE_FILE, "utf8")).commit
	: undefined;
const ref = process.argv[2] ?? pinned;
if (!ref) {
	console.error("usage: sync-design-skills.mjs <ref>  (no pin in design-skills/SOURCE.json)");
	process.exit(1);
}

function git(args, cwd) {
	const res = spawnSync("git", args, { cwd, encoding: "utf8" });
	if (res.status !== 0) {
		console.error(`git ${args.join(" ")} failed:\n${res.stderr}`);
		process.exit(1);
	}
	return res.stdout.trim();
}

const work = mkdtempSync(join(tmpdir(), "design-skills-"));
git(["init", "-q"], work);
git(["remote", "add", "origin", REPO], work);
git(["fetch", "-q", "--depth", "1", "origin", ref], work);
git(["checkout", "-q", "FETCH_HEAD"], work);
const commit = git(["rev-parse", "HEAD"], work);

// lstat, not stat: a link in the fetched repo could point outside it, and
// following it would copy local files into the published package.
function files(dir) {
	const out = [];
	for (const name of readdirSync(dir)) {
		const path = join(dir, name);
		const stat = lstatSync(path);
		if (stat.isSymbolicLink()) {
			console.error(`design-skills: ${path} is a symbolic link. Refusing to copy it.`);
			process.exit(1);
		}
		if (stat.isDirectory()) out.push(...files(path));
		else if (stat.isFile()) out.push(path);
	}
	return out;
}

const upstreamSkills = join(work, "skills");
const upstreamLicense = join(work, "LICENSE");
// The roots are checked too: `files` only sees what is below skills/.
if (!lstatSync(upstreamSkills).isDirectory() || !lstatSync(upstreamLicense).isFile()) {
	console.error("design-skills: skills/ must be a directory and LICENSE a file, not links.");
	process.exit(1);
}
const wanted = new Set();
for (const path of files(upstreamSkills)) {
	const rel = relative(upstreamSkills, path);
	wanted.add(rel);
	mkdirSync(dirname(join(DEST, rel)), { recursive: true });
	copyFileSync(path, join(DEST, rel));
}
copyFileSync(upstreamLicense, join(DEST, "LICENSE"));

const skills = readdirSync(upstreamSkills).filter((name) =>
	existsSync(join(upstreamSkills, name, "SKILL.md")),
);
writeFileSync(
	SOURCE_FILE,
	`${JSON.stringify({ repo: "emilkowalski/skills", commit, skills }, null, 2)}\n`,
);

const stale = files(DEST)
	.map((path) => relative(DEST, path))
	.filter((rel) => !["LICENSE", "SOURCE.json"].includes(rel) && !wanted.has(rel));

console.log(`design-skills: ${skills.length} skills at ${commit}`);
if (stale.length > 0) {
	console.log("Not upstream any more. Delete these by hand:");
	for (const rel of stale) console.log(`  ${rel}`);
}
