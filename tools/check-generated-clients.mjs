#!/usr/bin/env node
// Checks that every tracked pylon.client.ts matches what `pylon codegen
// client` generates from the pylon.manifest.json next to it. The generated
// client carries the error-code union (pylon_kernel::errors::ALL_CODES) and
// the typed CRUD surface, so a checked-in copy goes stale when either the
// codegen or the manifest changes.
//
// The files in the repo are not changed. Each client is generated into a
// temporary directory and compared byte for byte.
//
// Run: node tools/check-generated-clients.mjs [path/to/pylon]
//      (default target/debug/pylon; exit 1 when a file differs)

import { execFileSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { commandLine } from "./regenerate-command.mjs";

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const exe = process.platform === "win32" ? "pylon.exe" : "pylon";
const pylon = resolve(process.argv[2] ?? join(ROOT, "target", "debug", exe));

if (!existsSync(pylon)) {
  console.error(`check-generated-clients: no pylon binary at ${pylon}. Build it with \`cargo build -p pylon-cli\`.`);
  process.exit(1);
}

const clients = execFileSync("git", ["ls-files", "-z", "--", "*pylon.client.ts"], {
  cwd: ROOT,
  encoding: "utf8",
})
  .split("\0")
  .filter(Boolean);

const scratch = mkdtempSync(join(tmpdir(), "pylon-clients-"));
const stale = [];
const errors = [];
try {
  clients.forEach((client, index) => {
    const dir = dirname(client);
    const manifest = join(ROOT, dir, "pylon.manifest.json");
    if (!existsSync(manifest)) {
      errors.push(`${client}: no pylon.manifest.json next to it`);
      return;
    }
    const out = join(scratch, `${index}.ts`);
    try {
      execFileSync(pylon, ["codegen", "client", manifest, "--out", out], {
        cwd: join(ROOT, dir),
        stdio: ["ignore", "ignore", "pipe"],
      });
    } catch (e) {
      errors.push(`${client}: codegen failed: ${String(e.stderr ?? e.message).trim()}`);
      return;
    }
    if (!readFileSync(out).equals(readFileSync(join(ROOT, client)))) stale.push(client);
  });
} finally {
  rmSync(scratch, { recursive: true, force: true });
}

if (errors.length > 0 || stale.length > 0) {
  for (const e of errors) console.error(`check-generated-clients: ${e}`);
  if (stale.length > 0) {
    console.error(`check-generated-clients: ${stale.length} file(s) differ from the codegen output:`);
    for (const f of stale) console.error(`  ${f}`);
    // The same binary as the check, so the files match what it compares.
    const command = commandLine(
      pylon,
      "codegen client pylon.manifest.json --out pylon.client.ts",
      process.platform,
    );
    console.error(`Regenerate each one in its directory: ${command}`);
  }
  process.exit(1);
}
console.log(`check-generated-clients: ${clients.length} files match the codegen output`);
