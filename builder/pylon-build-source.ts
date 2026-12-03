// Getting the source onto the builder's disk.
//
// The control plane hands the builder one URL. It is either an object the
// control plane holds (a CLI upload: files at the top level) or GitHub's
// archive of a commit, which puts every file under one wrapper directory.
// PYLON_BUILD_SOURCE_STRIP is the number of leading directories to drop.
//
// The archive goes from the network to the disk in chunks, so its size is
// bounded by the disk and MAX_SOURCE_ARCHIVE_BYTES, not by memory.
//
// The control plane keeps the source of every deploy, with the files at the
// top level. It holds an upload already; for a GitHub archive the builder
// packs what it unpacked and puts it at PYLON_BUILD_SOURCE_PUT_URL.

import { existsSync } from "node:fs";
import { open } from "node:fs/promises";

/** The largest source archive a build accepts, compressed. */
export const MAX_SOURCE_ARCHIVE_BYTES = 500 * 1024 * 1024;

/** PYLON_BUILD_SOURCE_STRIP as a number. Unset or empty is 0. */
export function stripComponents(raw: string | undefined): number {
	if (raw === undefined || raw === "") return 0;
	if (!/^[0-9]$/.test(raw)) {
		throw new Error(`PYLON_BUILD_SOURCE_STRIP must be one digit, got "${raw}"`);
	}
	return Number(raw);
}

/**
 * Download the source archive to `dest` and return its size in bytes.
 *
 * Errors never include the URL: a GitHub archive URL carries a short-lived
 * token, and the build log is shown in the dashboard.
 */
export async function downloadSource(
	url: string,
	dest: string,
	maxBytes: number = MAX_SOURCE_ARCHIVE_BYTES,
): Promise<number> {
	const resp = await fetch(url);
	if (!resp.ok) throw new Error(`fetch source: HTTP ${resp.status}`);
	if (!resp.body) throw new Error("fetch source: the response has no body");
	const file = await open(dest, "w");
	let total = 0;
	try {
		for await (const chunk of resp.body) {
			total += chunk.byteLength;
			if (total > maxBytes) {
				throw new Error(
					`the source archive is over ${Math.floor(maxBytes / 1_048_576)} MB. ` +
						"Remove large files that the build does not need from the repository.",
				);
			}
			await file.write(chunk);
		}
	} finally {
		await file.close();
	}
	return total;
}

/** The `tar` command that unpacks the archive into `dest`. */
export function extractCommand(archive: string, dest: string, strip: number): string[] {
	const cmd = ["tar", "xzf", archive, "-C", dest];
	if (strip > 0) cmd.push(`--strip-components=${strip}`);
	return cmd;
}

/**
 * The `tar` command that packs the unpacked source for the control plane.
 * `names` are the entries of `dir`: naming each one keeps a leading `./` out
 * of the paths in the archive.
 */
export function packCommand(archive: string, dir: string, names: string[]): string[] {
	return ["tar", "czf", archive, "-C", dir, "--", ...names];
}

/**
 * Where the builder installs dependencies.
 *
 * `appDir` is where the app's own build runs. `installDir` is where
 * `bun install` runs. `workspace` is true when the install is one install at
 * the root of a JavaScript workspace, so `workspace:*` dependencies resolve
 * against the packages beside the app.
 *
 * With no app subdirectory, the source root is the app. With a subdirectory
 * and a package.json at the source root, the root is a workspace. With a
 * subdirectory and no package.json at the root, the repository is not a
 * JavaScript workspace (for example a Rust crate with a website folder), so
 * the app installs on its own in its subdirectory.
 */
export function installPlan(
	src: string,
	appSubdir: string,
	exists: (path: string) => boolean = existsSync,
): { appDir: string; installDir: string; workspace: boolean } {
	const subdir = appSubdir.replace(/^\/+|\/+$/g, "");
	if (subdir === "") return { appDir: src, installDir: src, workspace: false };
	const appDir = `${src}/${subdir}`;
	if (exists(`${src}/package.json`)) return { appDir, installDir: src, workspace: true };
	return { appDir, installDir: appDir, workspace: false };
}

/** Put the packed source at the control plane's signed URL. */
export async function uploadSource(url: string, archive: string): Promise<void> {
	const resp = await fetch(url, {
		method: "PUT",
		headers: { "content-type": "application/gzip" },
		body: Bun.file(archive),
	});
	if (!resp.ok) throw new Error(`upload source: HTTP ${resp.status}`);
}
