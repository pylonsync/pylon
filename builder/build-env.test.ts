import { afterAll, expect, test } from "bun:test";
import { mkdtempSync, rmdirSync, unlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const dir = mkdtempSync(join(tmpdir(), "pylon-build-env-"));
const command = join(dir, "mkdir");
afterAll(() => {
	unlinkSync(command);
	rmdirSync(dir);
});

test("builder commands inherit the build ID and no signed URLs", () => {
	const keys = [
		"PYLON_BUILD_SOURCE_URL", "PYLON_BUILD_SOURCE_PUT_URL", "PYLON_ARTIFACT_PUT_URL",
		"PYLON_ARTIFACT_COMPLETE_PUT_URL", "PYLON_ARTIFACT_LOG_PUT_URL",
		"PYLON_SERVICES_PUT_URL", "PYLON_ASSETS_PUT_URL",
	];
	// Stop the build at its first child. Print only the inherited key names.
	writeFileSync(command, '#!/bin/sh\n/usr/bin/env | /usr/bin/cut -d= -f1\nexit 1\n', { mode: 0o755 });
	const proc = Bun.spawnSync([process.execPath, join(import.meta.dir, "build.ts")], {
		env: {
			PATH: dir,
			PYLON_BUILD_ID: "fixture",
			...Object.fromEntries(keys.map(key => [key, "data:,fixture"])),
		},
	});
	expect(proc.exitCode).toBe(1);
	const output = proc.stdout.toString().split("\n");
	expect(output).toContain("PYLON_BUILD_ID");
	expect(keys.filter(key => output.includes(key))).toEqual([]);
});
