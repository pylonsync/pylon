import { afterAll, expect, test } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { downloadSource, extractCommand, installPlan, packCommand, stripComponents, uploadSource } from "./pylon-build-source";

const root = mkdtempSync(join(tmpdir(), "pylon-builder-source-"));
afterAll(() => rmSync(root, { recursive: true, force: true }));

async function run(cmd: string[], cwd?: string): Promise<void> {
	const proc = Bun.spawn(cmd, { cwd, stdout: "ignore", stderr: "pipe" });
	if ((await proc.exited) !== 0) throw new Error(await new Response(proc.stderr).text());
}

/** Serve one file, with no Content-Length, the way GitHub serves an archive. */
function serve(path: string, status = 200) {
	return Bun.serve({
		port: 0,
		fetch() {
			if (status !== 200) return new Response("no", { status });
			return new Response(Bun.file(path).stream());
		},
	});
}

test("stripComponents reads one digit and refuses anything else", () => {
	expect(stripComponents(undefined)).toBe(0);
	expect(stripComponents("")).toBe(0);
	expect(stripComponents("1")).toBe(1);
	expect(() => stripComponents("-1")).toThrow();
	expect(() => stripComponents("1; rm")).toThrow();
});

test("a GitHub archive lands with its wrapper directory removed", async () => {
	const repo = join(root, "repo/acme-app-0123abc");
	mkdirSync(join(repo, "functions"), { recursive: true });
	writeFileSync(join(repo, "app.ts"), "export default {}\n");
	writeFileSync(join(repo, "functions/hello.ts"), "export default 1\n");
	const archive = join(root, "github.tar.gz");
	await run(["tar", "czf", archive, "-C", join(root, "repo"), "acme-app-0123abc"]);

	const server = serve(archive);
	try {
		const dest = join(root, "download.tar.gz");
		const size = await downloadSource(`http://localhost:${server.port}/x`, dest);
		expect(size).toBe(readFileSync(archive).byteLength);

		const src = join(root, "src");
		mkdirSync(src);
		await run(extractCommand(dest, src, 1));
		expect(readFileSync(join(src, "app.ts"), "utf8")).toBe("export default {}\n");
		expect(existsSync(join(src, "functions/hello.ts"))).toBe(true);
		expect(existsSync(join(src, "acme-app-0123abc"))).toBe(false);
	} finally {
		server.stop(true);
	}
});

test("an uploaded archive is unpacked as it is", () => {
	expect(extractCommand("/a.tgz", "/src", 0)).toEqual(["tar", "xzf", "/a.tgz", "-C", "/src"]);
});

test("an archive over the limit stops the download", async () => {
	const big = join(root, "big.bin");
	writeFileSync(big, Buffer.alloc(300_000, 7));
	const server = serve(big);
	try {
		await expect(downloadSource(`http://localhost:${server.port}/x`, join(root, "big.out"), 100_000)).rejects.toThrow(
			/source archive is over/,
		);
	} finally {
		server.stop(true);
	}
});

test("a refused download names the status and not the URL", async () => {
	const server = serve("", 404);
	try {
		const url = `http://localhost:${server.port}/x?token=secret`;
		const err = await downloadSource(url, join(root, "none.out")).catch((e: Error) => e);
		expect(err).toBeInstanceOf(Error);
		expect((err as Error).message).toBe("fetch source: HTTP 404");
	} finally {
		server.stop(true);
	}
});

test("the unpacked source is packed with its files at the top level and uploaded", async () => {
	const src = join(root, "packed-src");
	mkdirSync(join(src, "functions"), { recursive: true });
	writeFileSync(join(src, "app.ts"), "export default {}\n");
	writeFileSync(join(src, ".env.example"), "A=1\n");
	writeFileSync(join(src, "functions/hello.ts"), "export default 1\n");
	const archive = join(root, "packed.tar.gz");
	await run(packCommand(archive, src, readdirSync(src)));

	const list = Bun.spawn(["tar", "tzf", archive], { stdout: "pipe" });
	const names = (await new Response(list.stdout).text()).trim().split("\n").sort();
	expect(names).toContain("app.ts");
	expect(names).toContain(".env.example");
	expect(names).toContain("functions/hello.ts");
	expect(names.some((name) => name.startsWith("./"))).toBe(false);

	let got: { method: string; type: string | null; size: number } | null = null;
	const server = Bun.serve({
		port: 0,
		async fetch(req) {
			got = { method: req.method, type: req.headers.get("content-type"), size: (await req.arrayBuffer()).byteLength };
			return new Response("");
		},
	});
	try {
		await uploadSource(`http://localhost:${server.port}/source`, archive);
		expect(got).toEqual({ method: "PUT", type: "application/gzip", size: readFileSync(archive).byteLength });
	} finally {
		server.stop(true);
	}
});

test("a refused source upload stops the build", async () => {
	const server = serve("", 403);
	try {
		const file = join(root, "tiny.tar.gz");
		writeFileSync(file, "x");
		await expect(uploadSource(`http://localhost:${server.port}/source`, file)).rejects.toThrow("upload source: HTTP 403");
	} finally {
		server.stop(true);
	}
});


test("an app at the source root installs at the root", () => {
	const src = mkdtempSync(join(root, "plan-root-"));
	writeFileSync(join(src, "package.json"), "{}");
	expect(installPlan(src, "")).toEqual({ appDir: src, installDir: src, workspace: false });
});

test("an app in a subdirectory of a JavaScript workspace installs once at the workspace root", () => {
	const src = mkdtempSync(join(root, "plan-workspace-"));
	writeFileSync(join(src, "package.json"), JSON.stringify({ workspaces: ["apps/*"] }));
	mkdirSync(join(src, "apps", "web"), { recursive: true });
	expect(installPlan(src, "/apps/web/")).toEqual({ appDir: `${src}/apps/web`, installDir: src, workspace: true });
});

test("an app in a subdirectory of a repository with no root package.json installs in its subdirectory", () => {
	// A Rust crate with a website folder: the root has Cargo.toml, not package.json.
	const src = mkdtempSync(join(root, "plan-crate-"));
	writeFileSync(join(src, "Cargo.toml"), "[package]\nname = \"crate\"\n");
	mkdirSync(join(src, "site"));
	writeFileSync(join(src, "site", "package.json"), "{}");
	expect(installPlan(src, "site")).toEqual({ appDir: `${src}/site`, installDir: `${src}/site`, workspace: false });
});
