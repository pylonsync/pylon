import { afterAll, expect, test } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { downloadSource, extractCommand, stripComponents } from "./pylon-build-source";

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
