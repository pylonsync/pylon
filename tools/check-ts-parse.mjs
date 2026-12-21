#!/usr/bin/env node
// Parse every .ts and .tsx file under a directory with the TypeScript
// compiler and report syntax errors. Used by tools/smoke-create-pylon.sh on
// each scaffolded project. Only syntax is checked: types, imports and path
// aliases are not resolved.
//
// Usage: node tools/check-ts-parse.mjs <dir> [label]
// Needs the root install (`bun install`) for the `typescript` package.

import { readFileSync, readdirSync } from "node:fs";
import { createRequire } from "node:module";
import { join } from "node:path";

const [dir, label = dir] = process.argv.slice(2);
if (!dir) {
  console.error("usage: node tools/check-ts-parse.mjs <dir> [label]");
  process.exit(2);
}

const require = createRequire(new URL("../package.json", import.meta.url));
let ts;
try {
  ts = require("typescript");
} catch {
  console.error("::error::The typescript package is missing. Run `bun install` at the repo root first.");
  process.exit(2);
}

function* sourceFiles(root) {
  for (const entry of readdirSync(root, { withFileTypes: true })) {
    if (entry.name === "node_modules") continue;
    const path = join(root, entry.name);
    if (entry.isDirectory()) yield* sourceFiles(path);
    else if (entry.isFile() && /\.tsx?$/.test(entry.name) && !entry.name.endsWith(".d.ts")) yield path;
  }
}

let errors = 0;
let files = 0;
for (const path of sourceFiles(dir)) {
  files += 1;
  const { diagnostics = [] } = ts.transpileModule(readFileSync(path, "utf8"), {
    fileName: path,
    reportDiagnostics: true,
    compilerOptions: { jsx: ts.JsxEmit.Preserve, module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ESNext },
  });
  for (const d of diagnostics) {
    if (d.category !== ts.DiagnosticCategory.Error) continue;
    errors += 1;
    const where = d.file && d.start !== undefined ? d.file.getLineAndCharacterOfPosition(d.start) : null;
    const at = where ? `${path}:${where.line + 1}:${where.character + 1}` : path;
    console.error(`::error::TS parse failed in ${label}: ${at}: ${ts.flattenDiagnosticMessageText(d.messageText, "\n")}`);
  }
}
if (errors > 0) process.exit(1);
console.log(`  parsed ${files} TypeScript files`);
