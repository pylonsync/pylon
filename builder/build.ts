// pylon-builder — one-shot build step for the Pylon Cloud build-artifact
// pipeline (RFC pylon-cloud/docs/rfc-deploy-build-pipeline.md).
//
// Runs on a throwaway, isolated Fly machine: fetch the customer's source (via a
// signed url — NO GitHub token ever reaches the builder), `bun install`, run
// the app build, assemble a FULL-PREBUILT bundle (code + node_modules +
// web/dist + public/), upload it to Tigris, and write a COMPLETE marker the
// control plane polls for (the machine self-destructs, so its exit code is
// gone). Exit 0 = bundle + marker uploaded; non-zero = the control plane sees
// no marker and marks the deploy failed, leaving the live app untouched.
//
// Env contract (all signed urls minted by the control plane; the builder holds
// no standing credentials):
//   PYLON_BUILD_SOURCE_URL          signed GET → source.tar.gz
//   PYLON_BUILD_SOURCE_STRIP        leading directories to drop from the
//                                    archive (1 for a GitHub archive; unset
//                                    for an upload)
//   PYLON_BUILD_SOURCE_PUT_URL      signed PUT ← the unpacked source as a
//                                    .tar.gz (set for a GitHub archive: the
//                                    control plane keeps each deploy's source)
//   PYLON_ARTIFACT_PUT_URL          signed PUT ← bundle.tar.gz  (ct: application/gzip)
//   PYLON_ARTIFACT_COMPLETE_PUT_URL signed PUT ← .complete JSON {sha256,size}
//   PYLON_ARTIFACT_LOG_PUT_URL      signed PUT ← build.log (optional; the
//                                    control plane surfaces it in the dashboard)
//   PYLON_SERVICES_PUT_URL          signed PUT ← services.tar.gz (set by a
//                                    control plane that deploys services)
//   PYLON_BUILD_ID                  for logs

import { existsSync } from "node:fs";
import { readFile, readdir, rm } from "node:fs/promises";
import { declaredServices, MAX_SERVICES_ARCHIVE_BYTES, packServices, type PackedService } from "./pylon-build-services";
import {
	downloadSource,
	extractCommand,
	installPlan,
	packCommand,
	stripComponents,
	uploadSource,
} from "./pylon-build-source";

const SRC = "/build/src";
const SOURCE_TAR = "/build/source.tar.gz";
const BUNDLE = "/build/bundle.tar.gz";
const SERVICES_STAGE = "/build/services";
const SERVICES_TAR = "/build/services.tar.gz";

// --- Build-log capture ---------------------------------------------------
// The machine self-destructs, so its stdout (Fly logs) is gone by the time
// the control plane notices completion. Tee everything — console.* AND every
// subprocess's stdout/stderr — into a buffer and PUT it to a signed url so the
// dashboard can show the full build log (success OR failure). Still mirrored to
// the real stdout so live Fly logs work during the build.
const logChunks: string[] = [];
const origLog = console.log.bind(console);
const origErr = console.error.bind(console);
console.log = (...a: unknown[]) => {
	logChunks.push(a.map(String).join(" ") + "\n");
	origLog(...a);
};
console.error = (...a: unknown[]) => {
	logChunks.push(a.map(String).join(" ") + "\n");
	origErr(...a);
};

async function drainToLog(
	stream: ReadableStream<Uint8Array> | null | undefined,
): Promise<void> {
	if (!stream) return;
	const dec = new TextDecoder();
	for await (const chunk of stream) {
		logChunks.push(dec.decode(chunk));
		process.stdout.write(chunk);
	}
}

let logFlushed = false;
async function flushLog(): Promise<void> {
	if (logFlushed) return;
	logFlushed = true;
	const url = logPutUrl;
	if (!url) return;
	try {
		await fetch(url, {
			method: "PUT",
			headers: { "content-type": "text/plain; charset=utf-8" },
			// Cap at ~256KB so a runaway build (huge npm output) can't blow the
			// object / the dashboard render; keep the TAIL (where errors are).
			body: logChunks.join("").slice(-262_144),
		});
	} catch {
		/* best-effort — logs are a nicety, never fail the build over them */
	}
}

// Keep signed URLs in the builder. Child processes inherit process.env.
function takeUrl(name: string): string | undefined {
	const value = process.env[name];
	delete process.env[name];
	return value;
}

const logPutUrl = takeUrl("PYLON_ARTIFACT_LOG_PUT_URL");

function requireUrl(name: string): string {
	const v = takeUrl(name);
	if (!v) {
		console.error(`[builder] missing required env ${name}`);
		process.exit(2);
	}
	return v;
}

async function sh(cmd: string[], cwd?: string): Promise<void> {
	console.log(`[builder] $ ${cmd.join(" ")}`);
	const proc = Bun.spawn(cmd, {
		cwd,
		stdout: "pipe",
		stderr: "pipe",
		env: process.env as Record<string, string>,
	});
	await Promise.all([drainToLog(proc.stdout), drainToLog(proc.stderr)]);
	const code = await proc.exited;
	if (code !== 0) {
		throw new Error(`command failed (exit ${code}): ${cmd.join(" ")}`);
	}
}

// Like `sh` but returns success instead of throwing — for steps that are
// allowed to fail without failing the deploy (e.g. probing whether a
// frontend's deps are installable in this bundle).
async function trySh(cmd: string[], cwd?: string): Promise<boolean> {
	console.log(`[builder] $ ${cmd.join(" ")}`);
	const proc = Bun.spawn(cmd, {
		cwd,
		stdout: "pipe",
		stderr: "pipe",
		env: process.env as Record<string, string>,
	});
	await Promise.all([drainToLog(proc.stdout), drainToLog(proc.stderr)]);
	return (await proc.exited) === 0;
}

async function sha256(path: string): Promise<{ hex: string; size: number }> {
	const file = Bun.file(path);
	const size = file.size;
	const hasher = new Bun.CryptoHasher("sha256");
	const stream = file.stream();
	for await (const chunk of stream) hasher.update(chunk);
	return { hex: hasher.digest("hex"), size };
}

/**
 * The `@pylonsync/*` version this build actually installed.
 *
 * Read from the resolved `node_modules`, not the package.json spec: a range
 * like `^0.4.0` is only a version after `bun install` picks one, and the
 * runtime image has to match what the code will actually import.
 *
 * `@pylonsync/functions` is the one that matters — it speaks the function
 * protocol to the Rust host over stdio, so a mismatch there is the one that
 * produces confusing failures rather than cosmetic drift. Falls back to
 * `sdk`, then `react`, for apps that don't use server functions.
 */
async function resolveInstalledSdkVersion(
	appDir: string,
	root: string,
): Promise<{ version: string | null; source: "declared" | "rewritten" | "unknown" }> {
	const pkgs = ["functions", "sdk", "react"];
	// The app dir first (a monorepo member can have its own node_modules),
	// then the workspace root where bun hoists.
	const roots = appDir === root ? [root] : [appDir, root];
	for (const dir of roots) {
		for (const name of pkgs) {
			const path = `${dir}/node_modules/@pylonsync/${name}/package.json`;
			try {
				const pkg = (await Bun.file(path).json()) as { version?: string };
				if (typeof pkg.version === "string" && pkg.version.length > 0) {
					return { version: pkg.version, source: "declared" };
				}
			} catch {
				/* not installed here — try the next candidate */
			}
		}
	}
	return { version: null, source: "unknown" };
}

async function main() {
	const sourceUrl = requireUrl("PYLON_BUILD_SOURCE_URL");
	const putUrl = requireUrl("PYLON_ARTIFACT_PUT_URL");
	const completeUrl = requireUrl("PYLON_ARTIFACT_COMPLETE_PUT_URL");
	const buildId = process.env.PYLON_BUILD_ID ?? "unknown";
	console.log(`[builder] build ${buildId} starting`);

	// 1. Fetch + extract source. The source URLs leave the environment before
	//    any of the app's own scripts run: a GitHub archive URL carries a token.
	const strip = stripComponents(process.env.PYLON_BUILD_SOURCE_STRIP);
	const sourcePutUrl = takeUrl("PYLON_BUILD_SOURCE_PUT_URL");
	const servicesPutUrl = takeUrl("PYLON_SERVICES_PUT_URL");
	const assetsPutUrl = takeUrl("PYLON_ASSETS_PUT_URL");
	await sh(["mkdir", "-p", SRC]);
	const sourceBytes = await downloadSource(sourceUrl, SOURCE_TAR);
	console.log(`[builder] source archive: ${(sourceBytes / 1_048_576).toFixed(1)} MB`);
	await sh(extractCommand(SOURCE_TAR, SRC, strip));
	if (sourcePutUrl) {
		// Before the install, so the copy holds the repository's files only.
		await sh(packCommand(SOURCE_TAR, SRC, await readdir(SRC)));
		await uploadSource(sourcePutUrl, SOURCE_TAR);
	}
	await rm(SOURCE_TAR, { force: true });

	// 2. Install deps.
	//
	//    PYLON_APP_SUBDIR (set by the control plane) marks a deploy from a
	//    subdirectory of a repository: the source is the whole repository and
	//    the app lives in the subdir. When the repository root is a JavaScript
	//    workspace, install once there; otherwise install the app on its own in
	//    its subdir (see installPlan).
	const appSubdir = process.env.PYLON_APP_SUBDIR ?? "";
	const {
		appDir,
		installDir,
		workspace: isWorkspaceDeploy,
	} = installPlan(SRC, appSubdir);
	// Set when we filled in `workspace:*` specs below; the marker uses it to
	// tell a version the app ASKED for from one we supplied.
	let workspaceRewritten = false;

	if (isWorkspaceDeploy) {
		// Workspace deploy: install ONCE at the workspace root. bun resolves every
		// `workspace:*` specifier against the bundled sibling packages (no npm
		// round-trip, no version skew — this is exactly how it works in local dev)
		// and hoists them into the root node_modules. The app, built/booted from
		// its subdir, resolves them by walking up. The lockfile that rode along
		// matches the (rewritten) pruned workspace, but we don't force --frozen:
		// the pruning may have trimmed members, so let bun re-resolve cleanly.
		console.log(`[builder] monorepo workspace deploy — app subdir: ${appSubdir}`);
		await sh(["bun", "install"], installDir);
	} else {
		if (installDir !== SRC) {
			console.log(
				`[builder] app subdir ${appSubdir} in a repository with no root package.json — installing the app on its own`,
			);
		}
		// Single-app deploy: the source is one app carved out of a monorepo, so
		// its package.json can still reference sibling workspace packages —
		// `"@pylonsync/*": "workspace:*"`. With no workspace root, `bun install`
		// can't resolve `workspace:` and ABORTS before installing the app's real
		// npm deps (clsx, lucide-react, …), leaving a half-populated node_modules.
		// Rewrite each `workspace:` spec to the published SDK version (PYLON_SDK_-
		// VERSION, matching the runtime image; falls back to "latest") so they
		// resolve from npm. NOTE: this only works for PUBLISHED workspace deps;
		// an unpublished one (e.g. examples/_shared) needs the monorepo path above.
		const pkgPath = `${installDir}/package.json`;
		try {
			const pkg = (await Bun.file(pkgPath).json()) as Record<string, unknown>;
			const sdkVersion = process.env.PYLON_SDK_VERSION || "latest";
			for (const field of [
				"dependencies",
				"devDependencies",
				"optionalDependencies",
				"peerDependencies",
			]) {
				const deps = pkg[field] as Record<string, string> | undefined;
				if (!deps) continue;
				for (const [name, spec] of Object.entries(deps)) {
					if (typeof spec === "string" && spec.startsWith("workspace:")) {
						deps[name] = sdkVersion;
						workspaceRewritten = true;
					}
				}
			}
			if (workspaceRewritten) {
				await Bun.write(pkgPath, JSON.stringify(pkg, null, 2));
				console.log(
					`[builder] rewrote workspace:* deps → ${sdkVersion} (standalone install)`,
				);
			}
		} catch (err) {
			console.error(`[builder] could not pre-process package.json: ${err}`);
		}

		// Install (frozen — the lockfile is the contract). EXCEPT when we rewrote
		// workspace specifiers: the lockfile that rode along is the monorepo's, so
		// a frozen install against it always fails. Drop it so bun re-resolves.
		if (workspaceRewritten) {
			await rm(`${installDir}/bun.lock`, { force: true });
			await rm(`${installDir}/bun.lockb`, { force: true });
		}
		const hasLock =
			!workspaceRewritten &&
			((await Bun.file(`${installDir}/bun.lock`).exists()) ||
				(await Bun.file(`${installDir}/bun.lockb`).exists()));
		await sh(
			hasLock ? ["bun", "install", "--frozen-lockfile"] : ["bun", "install"],
			installDir,
		);
	}

	// 3. Run the app's build script if it declares one (frontend build,
	//    build:content hooks, etc.). For a workspace deploy this is the app's
	//    OWN package.json in its subdir, run from there.
	const pkg = await Bun.file(`${appDir}/package.json`)
		.json()
		.catch(() => ({}) as Record<string, unknown>);
	const scripts = (pkg as { scripts?: Record<string, string> }).scripts ?? {};
	if (scripts.build) {
		await sh(["bun", "run", "build"], appDir);
	} else {
		console.log("[builder] no build script — skipping");
	}

	// 3b. Pre-build the SPA frontend (Pylon's `web/` / `apps/web/` convention).
	//     The runtime builds this at boot otherwise — but that happens on the
	//     LIVE machine AFTER the deploy flips, so a frontend build failure ships
	//     a broken app. Building it HERE makes the deploy atomic: a failure
	//     throws → no COMPLETE marker → the control plane marks the deploy failed
	//     and never touches the live machine. The built dist/ rides along in the
	//     bundle (step 4) and frontend.rs serves `<app>/web/dist` first, so the
	//     runtime skips its cold build entirely (bun.rs ensure_frontend_built).
	//
	//     Only for WORKSPACE deploys: there `web/` is a real workspace member
	//     (root install resolves its `workspace:*` / `@pylonsync/*` deps against
	//     the bundled siblings, exactly like dev). A single-app deploy has no
	//     workspace root, so `web/`'s workspace specifiers wouldn't resolve here
	//     — leave those to the runtime, which stages the symlinks itself.
	if (isWorkspaceDeploy) {
		for (const rel of ["web", "apps/web"]) {
			const webDir = `${appDir}/${rel}`;
			const webPkgFile = Bun.file(`${webDir}/package.json`);
			if (!(await webPkgFile.exists())) continue;
			const webPkg = (await webPkgFile
				.json()
				.catch(() => ({}))) as { scripts?: Record<string, string> };
			if (!webPkg.scripts?.build) continue;
			if (await Bun.file(`${webDir}/dist/index.html`).exists()) {
				console.log(
					`[builder] ${rel}/dist already built — skipping frontend build`,
				);
				break;
			}
			// Ensure web/'s own deps are present (its build tool + npm deps).
			// The root install covers it when web/ is a real workspace member
			// (git deploys of the full monorepo); a CLI-pruned bundle may not
			// install web/, so install it here. If that can't resolve (e.g. a
			// pruned bundle where web/'s `workspace:*` deps aren't satisfiable),
			// DON'T fail the deploy — leave the frontend to the runtime, which
			// stages workspace symlinks the builder can't. A real build failure
			// (deps present, build broken) DOES fail the deploy, atomically.
			if (!(await trySh(["bun", "install"], webDir))) {
				console.log(
					`[builder] ${rel}: deps not installable here (pruned bundle?) — leaving frontend build to the runtime`,
				);
				break;
			}
			console.log(`[builder] building frontend: ${rel}`);
			await sh(["bun", "run", "build"], webDir);
			break;
		}
	}

	// 3c. Pre-build the SSR client bundle (.pylon/client-build/) ONCE here, and —
	//     when a CDN is configured — publish its content-hashed assets so they're
	//     served off the app machines entirely (CDN), not rebuilt lazily on every
	//     machine at boot. Building it once means every machine serves IDENTICAL
	//     hashed asset names (no cross-machine 404 during a rollout), and lets the
	//     manifest bake absolute CDN urls (PYLON_PUBLIC_PREFIX). The runtime
	//     reuses this prebuilt bundle via the `.prebuilt` marker.
	//
	//     STRICTLY OPT-IN + ATOMIC: only when PYLON_PUBLIC_PREFIX + the assets
	//     upload url are set (CDN mode) AND every step succeeds do we ship the
	//     prebuilt client-build + report `clientAssets:true`. Any miss → we remove
	//     the partial build, report `clientAssets:false`, and the runtime falls
	//     back to its own lazy per-machine build (today's behavior). A broken or
	//     unconfigured pre-build never ships a broken app.
	// 3b-bis. Ensure the app manifest exists BEFORE anything reads it.
	// pylon.manifest.json is generated output and near-universally
	// gitignored, so it's usually absent from the shipped source. The
	// client pre-build below reads manifest-derived features from it —
	// fonts especially — and readManifestFonts() degrades to [] when the
	// file is missing, which shipped a customer site with its web fonts
	// silently gone. Derive it here with the same codegen the runtime
	// uses; if THAT fails, fail the build loudly rather than build a
	// degraded bundle.
	if (!existsSync(`${appDir}/pylon.manifest.json`)) {
		// Derive the manifest the way `pylon codegen` does INTERNALLY: run the
		// app entry with Bun, which prints the manifest JSON to stdout (app.ts /
		// schema.ts end with `console.log(JSON.stringify(manifest))`). This
		// builder image ships Bun + the app's installed @pylonsync/sdk but NOT
		// the `pylon` binary (it's a lean build box, not the runtime), so we
		// invoke Bun directly instead of shelling out to `pylon` — which isn't
		// on PATH here and failed every deploy of a repo that (correctly)
		// gitignores its manifest. Fail loudly on error rather than ship a
		// degraded bundle (missing fonts / SSR route metadata).
		const entry = ["app.ts", "schema.ts"].find((f) =>
			existsSync(`${appDir}/${f}`),
		);
		if (!entry) {
			throw new Error(
				"no app.ts or schema.ts found to derive pylon.manifest.json from — " +
					"cannot build the client bundle without a manifest.",
			);
		}
		console.log(
			`[builder] pylon.manifest.json absent — deriving from ${entry} via bun`,
		);
		// `--` stops Bun treating an entry that starts with `-` as a flag.
		const proc = Bun.spawn(["bun", "run", "--", entry], {
			cwd: appDir,
			stdout: "pipe",
			stderr: "pipe",
			env: process.env as Record<string, string>,
		});
		const [out, errText, code] = await Promise.all([
			new Response(proc.stdout).text(),
			new Response(proc.stderr).text(),
			proc.exited,
		]);
		if (code !== 0) {
			throw new Error(
				`app manifest could not be derived (bun run ${entry} exited ${code}): ` +
					`${errText.trim()}. The client bundle would silently lose ` +
					"manifest-driven features (fonts, SSR route metadata), so the " +
					"build stops here instead.",
			);
		}
		const manifestText = out.trim();
		try {
			JSON.parse(manifestText);
		} catch {
			throw new Error(
				`deriving the manifest from ${entry} produced no valid JSON on stdout ` +
					`(${manifestText.length} bytes). ${entry} must end with ` +
					`\`console.log(JSON.stringify(manifest))\`. stderr: ${errText.trim()}`,
			);
		}
		await Bun.write(`${appDir}/pylon.manifest.json`, manifestText);
	}

	// 3b-ter. Pack the services the app declares. They leave in their own
	// archive: the control plane deploys each one on its own machine, and the
	// app goes live only after they answer.
	let services: PackedService[] = [];
	let servicesArchive: { hex: string; size: number } | null = null;
	const declared = declaredServices(
		await Bun.file(`${appDir}/pylon.manifest.json`).json(),
	);
	if (declared.length > 0) {
		if (!servicesPutUrl) {
			throw new Error(
				`the app declares ${declared.length} service(s), and this host does not deploy services`,
			);
		}
		services = await packServices({
			appDir,
			services: declared,
			stageDir: SERVICES_STAGE,
			archivePath: SERVICES_TAR,
			run: sh,
		});
		servicesArchive = await sha256(SERVICES_TAR);
		if (servicesArchive.size > MAX_SERVICES_ARCHIVE_BYTES) {
			throw new Error(
				`services archive is ${(servicesArchive.size / 1048576).toFixed(1)} MB, over the ${MAX_SERVICES_ARCHIVE_BYTES / 1048576} MB limit`,
			);
		}
		const resp = await fetch(servicesPutUrl, {
			method: "PUT",
			headers: { "content-type": "application/gzip" },
			body: Bun.file(SERVICES_TAR),
		});
		if (!resp.ok) throw new Error(`upload services: HTTP ${resp.status}`);
		console.log(
			`[builder] packed ${services.length} service(s): ${services.map((s) => s.declaration.name).join(", ")}`,
		);
	}

	let clientAssetsPublished = false;
	const publicPrefix = process.env.PYLON_PUBLIC_PREFIX ?? "";
	const clientBuildDir = `${appDir}/.pylon/client-build`;
	if (publicPrefix && assetsPutUrl && existsSync(`${appDir}/app`)) {
		try {
			console.log(`[builder] pre-building SSR client bundle (public_prefix=${publicPrefix})`);
			// Run the bundler in-process from the app dir so process.cwd() — and the
			// PYLON_PUBLIC_PREFIX it bakes into the manifest — are the app's.
			await sh(
				[
					"bun",
					"-e",
					'await (await import("@pylonsync/functions/client-bundler")).buildClientBundle();',
				],
				appDir,
			);
			if (!existsSync(`${clientBuildDir}/manifest.json`)) {
				throw new Error("client bundle produced no manifest.json");
			}
			// Collect the content-hashed assets (NOT manifest.json — that stays
			// served same-origin by the app machine for client-side navigation) as
			// a small {files:[{path,b64}]} payload and PUT it to the presigned url;
			// the control plane fans it out to the public CDN bucket.
			const files: Array<{ path: string; b64: string }> = [];
			const walk = async (rel: string): Promise<void> => {
				const dir = rel ? `${clientBuildDir}/${rel}` : clientBuildDir;
				for (const ent of await readdir(dir, { withFileTypes: true })) {
					const childRel = rel ? `${rel}/${ent.name}` : ent.name;
					if (ent.isDirectory()) {
						await walk(childRel);
					} else if (ent.name !== "manifest.json" && ent.name !== ".prebuilt") {
						const buf = await readFile(`${clientBuildDir}/${childRel}`);
						files.push({ path: childRel, b64: buf.toString("base64") });
					}
				}
			};
			await walk("");
			const resp = await fetch(assetsPutUrl, {
				method: "PUT",
				headers: { "content-type": "application/json" },
				body: JSON.stringify({ files }),
			});
			if (!resp.ok) throw new Error(`upload client assets: HTTP ${resp.status}`);
			// Marker LAST: the runtime only reuses a COMPLETE prebuilt bundle.
			await Bun.write(`${clientBuildDir}/.prebuilt`, "1");
			clientAssetsPublished = true;
			console.log(`[builder] published ${files.length} client assets for CDN`);
		} catch (err) {
			console.error(
				`[builder] client pre-build/publish failed (${err}); runtime will build lazily`,
			);
			clientAssetsPublished = false;
			// Drop the partial build so it isn't shipped and the runtime rebuilds
			// cleanly with its own (local-prefix) manifest.
			await rm(clientBuildDir, { recursive: true, force: true }).catch(() => {});
		}
	}

	// 4. Assemble the FULL-PREBUILT bundle: everything the runtime needs at
	//    boot (app.ts, functions/, lib/, node_modules/, web/dist/, public/, …),
	//    minus VCS + dev/build-cache debris. Deterministic-ish: sorted names.
	//    `.pylon` is dropped EXCEPT `.pylon/client-build` — which ships only when
	//    the CDN pre-build above succeeded (else it was removed), carrying the
	//    prebuilt manifest + `.prebuilt` marker the runtime reuses.
	await sh([
		"tar",
		"czf",
		BUNDLE,
		"-C",
		SRC,
		"--exclude=./.git",
		"--exclude=./.github",
		"--exclude=./.pylon/*.db",
		"--exclude=./.pylon/*.db-shm",
		"--exclude=./.pylon/*.db-wal",
		"--exclude=./.pylon/cache",
		"--exclude=./.cache",
		"--exclude=./node_modules/.cache",
		"--exclude=./.turbo",
		"--exclude=./source.tar.gz",
		".",
	]);

	// 5. Hash for integrity (the app machine verifies this before extracting).
	const { hex, size } = await sha256(BUNDLE);
	console.log(`[builder] bundle ${(size / 1048576).toFixed(1)} MB sha256=${hex}`);

	// 6. Upload the bundle (content-type must match the presigned signature).
	const putResp = await fetch(putUrl, {
		method: "PUT",
		headers: { "content-type": "application/gzip" },
		body: Bun.file(BUNDLE),
	});
	if (!putResp.ok) throw new Error(`upload bundle: HTTP ${putResp.status}`);

	// 7. Write the COMPLETE marker LAST — its presence + contents are how the
	//    control plane knows the build succeeded and learns the verified hash.
	// The `@pylonsync/*` version the app actually installed. The control
	// plane boots the machine on the matching runtime image, so the binary
	// and the packages that talk to it over the function protocol are
	// always the same release. Reported from the resolved node_modules
	// rather than the package.json spec, because a range like `^0.4.0`
	// only becomes a version at install time.
	const installed = await resolveInstalledSdkVersion(appDir, SRC);
	if (workspaceRewritten) installed.source = "rewritten";

	const marker = JSON.stringify({
		sha256: hex,
		size,
		buildId,
		ok: true,
		// True only when the SSR client assets were pre-built + uploaded for the
		// CDN (step 3c). The control plane uses this to decide whether to fan the
		// assets out to the public bucket and point machines at the CDN.
		clientAssets: clientAssetsPublished,
		sdkVersion: installed.version,
		// "declared" — the app asked for this version, so the runtime should
		// follow it. "rewritten" — the deps were `workspace:*` and we filled
		// in the runtime's own version above, which makes it a restatement of
		// the runtime rather than a request; the control plane must not treat
		// it as an instruction to change anything.
		sdkVersionSource: installed.source,
		// The declared services with a hash of each one's files, and the
		// archive they are in. Absent when the app declares none.
		...(servicesArchive
			? { services, servicesSha256: servicesArchive.hex, servicesSize: servicesArchive.size }
			: {}),
	});
	console.log(`[builder] build ${buildId} done`);
	// Flush the build log to Tigris BEFORE the COMPLETE marker so it's already
	// there the instant the control plane sees completion and reads it.
	await flushLog();

	const completeResp = await fetch(completeUrl, {
		method: "PUT",
		headers: { "content-type": "application/json" },
		body: marker,
	});
	if (!completeResp.ok) {
		throw new Error(`write complete marker: HTTP ${completeResp.status}`);
	}
}

main().catch(async (err) => {
	console.error(`[builder] FAILED: ${err?.message ?? err}`);
	// Persist the log on failure too — a failed build's log is the whole point.
	// The control plane surfaces it when the deploy is marked failed.
	await flushLog();
	process.exit(1);
});
