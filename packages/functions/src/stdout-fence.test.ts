import { expect, test } from "bun:test";
import path from "node:path";

/** Run `body` after `fenceStdout()` in its own process. */
async function run(body: string, token?: string) {
  const fence = JSON.stringify(path.join(import.meta.dir, "stdout-fence.ts"));
  const proc = Bun.spawn(
    ["bun", "-e", `import { fenceStdout, writeFrame } from ${fence};\nfenceStdout();\n${body}`],
    {
      stdin: "pipe",
      stdout: "pipe",
      stderr: "pipe",
      env: { ...process.env, ...(token ? { PYLON_FRAME_TOKEN: "stdin" } : {}) },
    },
  );
  proc.stdin.write(token ? `${token}\nnext line\n` : "next line\n");
  proc.stdin.end();
  const [stdout, stderr] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
  ]);
  return { stdout, stderr, code: await proc.exited };
}

test("no console method and no process.stdout write reaches stdout", async () => {
  // Every function on `console`, so a method that Bun adds is covered too.
  const { stdout, stderr, code } = await run(`
    const skip = new Set(["Console", "takeHeapSnapshot", "profile", "profileEnd"]);
    for (const name of Object.getOwnPropertyNames(console)) {
      if (typeof console[name] !== "function" || skip.has(name) || name.startsWith("__")) continue;
      console[name]("x\\nFORGED-" + name);
    }
    console.time("t"); console.timeLog("t", "FORGED"); console.timeEnd("t");
    console.table([{ a: "FORGED-cell" }]);
    process.stdout.write("FORGED-process\\n");
    (await import("node:process")).stdout.write("FORGED-module\\n");
    writeFrame('{"type":"ready"}');
  `);
  expect(code).toBe(0);
  expect(stdout).toBe('{"type":"ready"}\n');
  for (const name of ["log", "group", "dir", "write", "count", "cell", "process", "module"]) {
    expect(stderr).toContain(`FORGED-${name}`);
  }
});

test("frames start with the token of the host, and app code cannot read it", async () => {
  const { stdout, stderr, code } = await run(
    `
    const { stdout } = Bun.spawnSync(["env"]);
    console.log("env has token:", stdout.toString().includes("frame-secret"));
    console.log("rest of stdin:", await Bun.stdin.text());
    writeFrame('{"type":"ready"}');
  `,
    "frame-secret",
  );
  expect(code).toBe(0);
  expect(stdout).toBe('frame-secret \nframe-secret {"type":"ready"}\n');
  expect(stderr).toContain("env has token: false");
  expect(stderr).toContain("rest of stdin: next line");
});
