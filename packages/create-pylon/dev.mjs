#!/usr/bin/env node
/**
 * Template dev harness — iterate on a create-pylon template without
 * re-scaffolding by hand.
 *
 *   node packages/create-pylon/dev.mjs <template> [port]
 *   node packages/create-pylon/dev.mjs default        # the default template, port 4321
 *   node packages/create-pylon/dev.mjs todo 4480
 *
 * What it does:
 *   1. Substitutes the template's placeholders and copies it into a runnable
 *      work dir (default: <os-tmp>/pylon-tpl-dev/<template>), installs deps
 *      once (cached across runs).
 *   2. Watches the real template dir and re-syncs any file you change into the
 *      work dir — so `pylon dev`'s hot-reload picks up your edits live.
 *   3. Runs `pylon dev` in the work dir.
 *
 * Edit files under packages/create-pylon/templates/<template>/ and the running
 * app reloads. This is a maintainer tool — it is NOT shipped in the npm package
 * (only `bin` + `templates` are published).
 */

import {
  cpSync,
  existsSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  rmSync,
  watch,
  writeFileSync,
  statSync,
} from "node:fs";
import { dirname, join, relative, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { tmpdir } from "node:os";
import { spawn, spawnSync } from "node:child_process";

const HERE = dirname(fileURLToPath(import.meta.url));
const TEMPLATES = resolve(HERE, "templates");
const PKG_VERSION = JSON.parse(
  readFileSync(resolve(HERE, "package.json"), "utf8"),
).version;

const [, , template, portArg] = process.argv;
const port = portArg || "4321";

if (!template) {
  console.error(
    "usage: node packages/create-pylon/dev.mjs <template> [port]\n" +
      "       template is a unified template dir name (default, todo, barebones, consumer, chat, waitlist, local-service, restaurant, creator, shop, agency, marketplace, directory, ai-chat, ai-studio)",
  );
  process.exit(1);
}

const srcDir = join(TEMPLATES, template);
if (!existsSync(join(srcDir, "app.ts"))) {
  console.error(
    `error: ${srcDir} is not a runnable unified template (no app.ts). ` +
      `This harness only runs single-app templates.`,
  );
  process.exit(1);
}

const workDir = join(tmpdir(), "pylon-tpl-dev", template);

// Placeholder substitution — mirror the scaffolder's so the dev copy matches a
// real `npm create` output (minus interactive bits).
const APP = `${template}-dev`;
function substitute(text) {
  return text
    .replaceAll("__APP_NAME__", APP)
    .replaceAll("__APP_NAME_KEBAB__", APP)
    .replaceAll("__APP_NAME_SNAKE__", APP.replaceAll("-", "_"))
    .replaceAll("__PYLON_VERSION__", PKG_VERSION)
    .replaceAll("__RUN_DEV__", "pylon dev")
    .replaceAll("__OWNER_EMAIL__", process.env.PYLON_OWNER_EMAIL ?? "owner@example.com");
}

const TEXT_EXT = new Set([
  ".ts",
  ".tsx",
  ".js",
  ".mjs",
  ".json",
  ".css",
  ".md",
  ".html",
  ".txt",
]);

// Copy one template file → work dir, restoring the names the scaffolder
// restores on publish: `gitignore` → `.gitignore` and `bunfig` → `bunfig.toml`
// (npm strips dotfiles, and refuses to ship a literal `bunfig.toml`, so
// templates ship both renamed). Without the bunfig rename Bun ignores the
// config, the happy-dom `[test] preload` never runs, and every component test
// fails with `document is not defined` — a spurious failure the real
// `create-pylon` scaffold never has. Keep this rename set in sync with
// bin/create-pylon.js.
// The shared shadcn kit (templates/_ui) is copied over every frontend
// template, the same as create-pylon does.
const uiDir = join(TEMPLATES, "_ui");
const hasFrontend = existsSync(join(srcDir, "app"));

function destFor(rel) {
  return rel === "gitignore" ? ".gitignore" : rel === "bunfig" ? "bunfig.toml" : rel;
}

function syncFile(rel, baseDir = srcDir) {
  const from = join(baseDir, rel);
  if (!existsSync(from) || statSync(from).isDirectory()) return;
  const destRel = destFor(rel);
  const to = join(workDir, destRel);
  mkdirSync(dirname(to), { recursive: true });
  const ext = destRel.slice(destRel.lastIndexOf("."));
  if (TEXT_EXT.has(ext) || destRel === ".gitignore") {
    writeFileSync(to, substitute(readFileSync(from, "utf8")));
  } else {
    cpSync(from, to);
  }
}

// Initial full copy: walk every template file through syncFile (which applies
// substitution + the gitignore rename). Empty dirs are irrelevant.
function fullSync() {
  walk(srcDir, srcDir);
  if (hasFrontend) walk(uiDir, uiDir);
}
// Installed packages and the dev database are never template files. A path
// with either directory in it is not copied, and its deletion is not mirrored.
const IGNORED_DIRS = new Set(["node_modules", ".pylon"]);
const isIgnored = (rel) => rel.split(sep).some((part) => IGNORED_DIRS.has(part));

function walk(dir, baseDir) {
  for (const name of readdirSync(dir)) {
    if (IGNORED_DIRS.has(name)) continue;
    const full = join(dir, name);
    if (statSync(full).isDirectory()) walk(full, baseDir);
    else syncFile(relative(baseDir, full), baseDir);
  }
}

const firstRun = !existsSync(join(workDir, "node_modules"));
console.log(
  `[tpl-dev] ${template} → ${workDir}${firstRun ? " (first run: install)" : ""}`,
);
rmSync(join(workDir, "app"), { recursive: true, force: true });
rmSync(join(workDir, "components"), { recursive: true, force: true });
mkdirSync(workDir, { recursive: true });
fullSync();

if (firstRun) {
  const r = spawnSync("bun", ["install"], { cwd: workDir, stdio: "inherit" });
  if (r.status !== 0) {
    console.error("[tpl-dev] bun install failed");
    process.exit(1);
  }
}

// Watch the template and the kit, and re-sync changed files live.
let timer = null;
const pending = new Set();
function onChange(baseDir) {
  return (_event, filename) => {
    if (!filename || isIgnored(filename)) return;
    pending.add(join(baseDir, filename));
    clearTimeout(timer);
    timer = setTimeout(() => {
      for (const full of pending) {
        const fromKit = full.startsWith(uiDir + sep);
        const rel = relative(fromKit ? uiDir : srcDir, full);
        try {
          // A kit file wins over a template file at the same path, as in a
          // scaffold. When neither exists any more, the copy is removed so
          // an import of a deleted file fails here too.
          if (hasFrontend && existsSync(join(uiDir, rel))) syncFile(rel, uiDir);
          else if (existsSync(join(srcDir, rel))) syncFile(rel);
          else rmSync(join(workDir, destFor(rel)), { force: true });
          console.log(`[tpl-dev] synced ${fromKit ? "_ui/" : ""}${rel}`);
        } catch {
          /* file may have been removed mid-write; ignore */
        }
      }
      pending.clear();
    }, 80);
  };
}
const watchers = [watch(srcDir, { recursive: true }, onChange(srcDir))];
if (hasFrontend) watchers.push(watch(uiDir, { recursive: true }, onChange(uiDir)));
const closeWatchers = () => {
  for (const w of watchers) w.close();
};

console.log(`[tpl-dev] watching ${srcDir}${hasFrontend ? " and the kit" : ""} — edit and save to hot-reload`);
const dev = spawn("pylon", ["dev", "--port", port], {
  cwd: workDir,
  stdio: "inherit",
});

function shutdown() {
  closeWatchers();
  dev.kill("SIGINT");
  process.exit(0);
}
process.on("SIGINT", shutdown);
process.on("SIGTERM", shutdown);
dev.on("exit", (code) => {
  closeWatchers();
  process.exit(code ?? 0);
});
