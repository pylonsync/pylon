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

test("PowerShell gets curly single quotes doubled", () => {
  assert.equal(
    commandLine("C:\\Users\\O\u2019Neil \u2018x\u201A\u201B\\pylon.exe", ARGS, "win32"),
    `& 'C:\\Users\\O\u2019\u2019Neil \u2018\u2018x\u201A\u201A\u201B\u201B\\pylon.exe' ${ARGS}`,
  );
});
