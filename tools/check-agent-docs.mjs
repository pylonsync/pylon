#!/usr/bin/env node
// Checks the markdown that coding agents read in this repo against the code.
//
// 1. CLAUDE.md only imports AGENTS.md, so the root rules have one source.
// 2. No env var that switches off a verification step (PYLON_*_INSECURE,
//    *_NO_VERIFY, ...) is read anywhere in the code.
// 3. Every repo path named in backticks in an agent doc exists.
// 4. Every PYLON_* env var named in an agent doc is read by the code.
// 5. Agent docs do not teach patterns that `pylon verify` rejects.
//
// Run: node tools/check-agent-docs.mjs  (exit 1 on any failure)

import { execFileSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const failures = [];
const fail = (file, msg) => failures.push(`${file}: ${msg}`);

function tracked(...pathspecs) {
  return execFileSync("git", ["ls-files", "-z", "--", ...pathspecs], {
    cwd: ROOT,
    encoding: "utf8",
  })
    .split("\0")
    .filter((f) => f && existsSync(join(ROOT, f)));
}
const read = (f) => readFileSync(join(ROOT, f), "utf8");

// Markdown an agent reads as instructions or as a map of the code. Dated
// operational records (docs/ops/SECURITY_*, docs/ops/security-daily) are
// history, not instructions, and are not checked.
const AGENT_DOCS = tracked(
  "AGENTS.md",
  "CLAUDE.md",
  "ARCHITECTURE.md",
  "CONTRIBUTING.md",
  ".github/RELEASING.md",
  "docs/*.md",
  "docs/**/*.md",
  "skills/**/*.md",
  "packages/create-pylon/templates/*/AGENTS.md",
).filter((f) => !/^docs\/ops\/(SECURITY_|security-daily\/)/.test(f));

// ── 1. One source for the root rules ──────────────────────────────────────
for (const f of ["AGENTS.md", "CLAUDE.md"]) {
  if (!existsSync(join(ROOT, f))) fail(f, "is missing; the root rules live in AGENTS.md and CLAUDE.md imports them");
}
if (existsSync(join(ROOT, "CLAUDE.md"))) {
  const lines = read("CLAUDE.md")
    .split("\n")
    .map((l) => l.trim())
    .filter((l) => l && !l.startsWith("#") && !l.startsWith("<!--"));
  if (lines.length !== 1 || lines[0] !== "@AGENTS.md") {
    fail("CLAUDE.md", "must contain only `@AGENTS.md`; put rules in AGENTS.md");
  }
}

// ── 2. No verification bypass switches ────────────────────────────────────
// An env var that turns a security check off ships an insecure mode that a
// deploy can enable by mistake. Add a name here only with a reason.
const BYPASS_ALLOWED = new Set([
  // Skips the Have I Been Pwned password lookup, which needs the network.
  // The password policy itself still runs. Used by tests.
  "PYLON_DISABLE_HIBP",
  // Lets unauthenticated clients open the dedicated SSE port in production.
  // Existing deploys may set it; removing it is a breaking change to decide
  // on its own.
  "PYLON_SSE_PORT_ACKNOWLEDGE_UNAUTH",
]);
const BYPASS =
  /\bPYLON_[A-Z0-9_]*(INSECURE|NO_VERIFY|SKIP_VERIF|DISABLE_VERIF|SKIP_AUTH|NO_AUTH|UNAUTH|ALLOW_UNSIGNED|UNSAFE|DANGEROUS)[A-Z0-9_]*\b/g;
const CODE = tracked("crates", "packages", "apps", "builder", "docker", "Dockerfile").filter(
  (f) => /\.(rs|ts|tsx|js|mjs|sh|toml|ya?ml|json|swift|cs)$|Dockerfile$/.test(f) && !f.includes("/node_modules/"),
);
for (const f of CODE) {
  for (const m of read(f).matchAll(BYPASS)) {
    if (!BYPASS_ALLOWED.has(m[0])) {
      fail(f, `\`${m[0]}\` looks like a switch that turns off verification; implement the check instead`);
    }
  }
}

// ── 3 + 4. Paths and env vars named in agent docs ─────────────────────────
const REPO_PATH = /^(crates|packages|apps|docs|tools|scripts|skills|examples|\.github)\/[\w.@()[\]/-]+$/;
// The skill and the template AGENTS.md describe a scaffolded app, so their
// paths resolve against the template trees, not the repo root.
const TEMPLATES = "packages/create-pylon/templates";
// A template tree is templates/<name>, or templates/<platform>/<name> for the
// platform layers (backend, expo, ios) that monorepo scaffolds stack.
const PLATFORM_LAYERS = new Set(["backend", "expo", "ios"]);
function templateTree(file) {
  const parts = file.split("/");
  const depth = PLATFORM_LAYERS.has(parts[3]) ? 5 : 4;
  return parts.slice(0, depth).join("/");
}
const APP_TREES = [...new Set(tracked(TEMPLATES).map(templateTree))];
// Only the monorepo layout (apps/<name>/...) is a claim about what the
// scaffolder writes. Paths under app/ or functions/ are examples of files
// the reader creates.
const APP_PATH = /^apps\/[\w.@()[\]/-]*$/;
function describesApp(doc) {
  return doc.startsWith("skills/") || doc.startsWith(`${TEMPLATES}/`);
}
// Env var names that appear in code outside comments. A name that only a
// comment mentions is not read by anything.
let codeEnvNames = null;
// Line-based on purpose: a block-comment regex would also match `/*` inside
// strings such as globs and swallow the code after it.
function stripComments(src) {
  return src
    .replace(/(^|[^:"'`\\])\/\/.*$/gm, "$1")
    .replace(/^\s*(#|\*|\/\*).*$/gm, "");
}
function codeReads(name) {
  if (codeEnvNames === null) {
    codeEnvNames = new Set();
    for (const f of CODE) {
      for (const m of stripComments(read(f)).matchAll(/\bPYLON_[A-Z0-9_]*[A-Z0-9]\b/g)) {
        codeEnvNames.add(m[0]);
      }
    }
  }
  return codeEnvNames.has(name);
}
for (const doc of AGENT_DOCS) {
  const text = read(doc);
  const roots = describesApp(doc) ? APP_TREES : ["."];
  const pattern = describesApp(doc) ? APP_PATH : REPO_PATH;
  for (const m of text.matchAll(/`([^`\n]+)`/g)) {
    const raw = m[1].trim();
    const path = raw.replace(/:\d+(-\d+)?$/, "").replace(/[.,;]$/, "");
    if (!pattern.test(path) || /[*<>{}]|\.\.\./.test(path)) continue;
    if (!roots.some((r) => existsSync(join(ROOT, r, path)))) {
      fail(doc, `names \`${raw}\`, which does not exist`);
    }
  }
  for (const m of new Set(text.match(/\bPYLON_[A-Z0-9_]*[A-Z0-9]\b/g) ?? [])) {
    if (!codeReads(m)) fail(doc, `names \`${m}\`, which no code reads`);
  }
}

// ── 5. Patterns `pylon verify` rejects ────────────────────────────────────
// `find_use_promise_all` in crates/cli/src/commands/verify.rs rejects any
// `use(Promise.all(` in a page; a doc that shows it sends agents into that
// error. Same match: `use(` not preceded by an identifier character or `.`.
for (const doc of AGENT_DOCS) {
  const text = read(doc);
  for (const m of text.matchAll(/(^|[^\w$.])use\(\s*Promise\.all\(/g)) {
    const line = text.slice(0, m.index + m[1].length).split("\n").length;
    fail(`${doc}:${line}`, "shows `use(Promise.all(...))`, which `pylon verify` rejects");
  }
}

if (failures.length) {
  console.error(`check-agent-docs: ${failures.length} problem(s)\n`);
  for (const f of failures) console.error(`  ${f}`);
  process.exit(1);
}
console.log(`check-agent-docs: ${AGENT_DOCS.length} docs, ${CODE.length} code files OK`);
