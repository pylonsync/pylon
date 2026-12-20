import assert from "node:assert/strict";
import { test } from "node:test";

import { commandLine } from "./regenerate-command.mjs";

const ARGS = "codegen client pylon.manifest.json --out pylon.client.ts";

test("a POSIX shell gets the path in single quotes", () => {
  assert.equal(
    commandLine("/home/o'neil/pylon/target/debug/pylon", ARGS, "linux"),
    `'/home/o'\\''neil/pylon/target/debug/pylon' ${ARGS}`,
  );
});

test("PowerShell gets the call operator and doubled apostrophes", () => {
  assert.equal(
    commandLine("C:\\Users\\o'neil\\pylon\\target\\debug\\pylon.exe", ARGS, "win32"),
    `& 'C:\\Users\\o''neil\\pylon\\target\\debug\\pylon.exe' ${ARGS}`,
  );
});
