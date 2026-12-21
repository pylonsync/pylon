/**
 * Wire shapes of ctx.files.info and ctx.files.read (runtime.ts). Same
 * child-process harness as runtime-vector.test.ts: the probe emits frames,
 * and for read the test replies so the bytes come back decoded.
 */
import { expect, test } from "bun:test";
import { fileUrlTtl } from "./file-url-ttl";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const RUNTIME = join(import.meta.dir, "runtime.ts");

const SCRIPT = `
import { buildActionFiles, buildFiles } from ${JSON.stringify(RUNTIME)};

buildFiles("c_i").info("file_1").catch(() => {});
buildActionFiles("c_r").read("file_2").then((f) => {
  process.stdout.write(JSON.stringify({ probe: "read", id: f.id, size: f.size, contentType: f.contentType, text: new TextDecoder().decode(f.data) }) + "\\n");
  process.exit(0);
}).catch((e) => { console.log(JSON.stringify({ probe: "error", message: String(e) })); process.exit(1); });
setTimeout(() => process.exit(2), 3000);
`;

test("info and read emit files_op frames, and read decodes the bytes", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pylon-fn-files-"));
  const scriptPath = join(dir, "probe.ts");
  writeFileSync(scriptPath, SCRIPT);
  const proc = Bun.spawn(["bun", scriptPath], {
    stdin: "pipe",
    stdout: "pipe",
    stderr: "pipe",
    env: { ...process.env, PYLON_HOST_OP_IDS: "1" },
  });
  const frames: Record<string, any>[] = [];
  let replied = false;
  const decoder = new TextDecoder();
  let buffered = "";
  for await (const chunk of proc.stdout) {
    buffered += decoder.decode(chunk);
    const lines = buffered.split("\n");
    buffered = lines.pop() ?? "";
    for (const line of lines) {
      if (!line.trim().startsWith("{")) continue;
      const frame = JSON.parse(line);
      frames.push(frame);
      if (frame.type === "files_op" && frame.op === "read" && !replied) {
        replied = true;
        const data = Buffer.from("hello file").toString("base64");
        proc.stdin.write(
          JSON.stringify({ type: "result", call_id: frame.call_id, op_id: frame.op_id, data: { id: "file_2", contentType: "text/plain", size: 10, data_base64: data } }) + "\n",
        );
        proc.stdin.flush();
      }
    }
  }
  await proc.exited;
  expect(frames.find((f) => f.type === "files_op" && f.op === "info")).toMatchObject({
    call_id: "c_i",
    op_id: expect.stringMatching(/^c_i#\d+$/),
    file_id: "file_1",
  });
  expect(frames.find((f) => f.type === "files_op" && f.op === "read")).toMatchObject({
    call_id: "c_r",
    op_id: expect.stringMatching(/^c_r#\d+$/),
    file_id: "file_2",
  });
  expect(frames.find((f) => f.probe === "read")).toEqual({ probe: "read", id: "file_2", size: 10, contentType: "text/plain", text: "hello file" });
});

const FETCH_SCRIPT = `
import { buildActionFiles } from ${JSON.stringify(RUNTIME)};

buildActionFiles("c_u").storeFromUrl("https://media.example.com/take.mp4", { name: "take.mp4", public: false }).catch(() => {});
buildActionFiles("c_e").externalUrl("private_f1", { ttlSecs: 7200 }).then((url) => {
  process.stdout.write(JSON.stringify({ probe: "external", url }) + "\\n");
  process.exit(0);
}).catch((e) => { console.log(JSON.stringify({ probe: "error", message: String(e) })); process.exit(1); });
setTimeout(() => process.exit(2), 3000);
`;

test("storeFromUrl and externalUrl emit files_op frames, and externalUrl returns the URL", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pylon-fn-files-url-"));
  const scriptPath = join(dir, "probe.ts");
  writeFileSync(scriptPath, FETCH_SCRIPT);
  const proc = Bun.spawn(["bun", scriptPath], {
    stdin: "pipe",
    stdout: "pipe",
    stderr: "pipe",
    env: { ...process.env, PYLON_HOST_OP_IDS: "1" },
  });
  const frames: Record<string, any>[] = [];
  const decoder = new TextDecoder();
  let buffered = "";
  for await (const chunk of proc.stdout) {
    buffered += decoder.decode(chunk);
    const lines = buffered.split("\n");
    buffered = lines.pop() ?? "";
    for (const line of lines) {
      if (!line.trim().startsWith("{")) continue;
      const frame = JSON.parse(line);
      frames.push(frame);
      if (frame.type === "files_op" && frame.op === "external_url") {
        proc.stdin.write(
          JSON.stringify({ type: "result", call_id: frame.call_id, op_id: frame.op_id, data: { url: "https://bucket.example.com/f1?sig=x" } }) + "\n",
        );
        proc.stdin.flush();
      }
    }
  }
  await proc.exited;
  expect(frames.find((f) => f.type === "files_op" && f.op === "store_from_url")).toEqual({
    type: "files_op",
    call_id: "c_u",
    op_id: expect.stringMatching(/^c_u#\d+$/),
    op: "store_from_url",
    url: "https://media.example.com/take.mp4",
    name: "take.mp4",
    content_type: null,
    public: false,
  });
  expect(frames.find((f) => f.type === "files_op" && f.op === "external_url")).toEqual({
    type: "files_op",
    call_id: "c_e",
    op_id: expect.stringMatching(/^c_e#\d+$/),
    op: "external_url",
    file_id: "private_f1",
    ttl_secs: 7200,
  });
  expect(frames.find((f) => f.probe === "external")).toEqual({ probe: "external", url: "https://bucket.example.com/f1?sig=x" });
});

/** Run a probe script; `reply` answers frames. Returns every frame and probe line. */
/** A host that sets PYLON_HOST_OP_IDS=1 and echoes each files op's op_id. */
const OP_ID_HOST = { PYLON_HOST_OP_IDS: "1" };

async function runProbe(
  script: string,
  reply: (frame: Record<string, any>, send: (msg: unknown) => void) => void,
  env: Record<string, string> = OP_ID_HOST,
): Promise<Record<string, any>[]> {
  const dir = mkdtempSync(join(tmpdir(), "pylon-fn-files-probe-"));
  const scriptPath = join(dir, "probe.ts");
  writeFileSync(scriptPath, script);
  const hostEnv: Record<string, string | undefined> = { ...process.env, ...env };
  if (!("PYLON_HOST_OP_IDS" in env)) delete hostEnv.PYLON_HOST_OP_IDS;
  const proc = Bun.spawn(["bun", scriptPath], { stdin: "pipe", stdout: "pipe", stderr: "pipe", env: hostEnv });
  const send = (msg: unknown) => {
    proc.stdin.write(JSON.stringify(msg) + "\n");
    proc.stdin.flush();
  };
  const frames: Record<string, any>[] = [];
  const decoder = new TextDecoder();
  let buffered = "";
  for await (const chunk of proc.stdout) {
    buffered += decoder.decode(chunk);
    const lines = buffered.split("\n");
    buffered = lines.pop() ?? "";
    for (const line of lines) {
      if (!line.trim().startsWith("{")) continue;
      const frame = JSON.parse(line);
      frames.push(frame);
      reply(frame, send);
    }
  }
  await proc.exited;
  return frames;
}

const ORDER_SCRIPT = `
import { buildActionFiles } from ${JSON.stringify(RUNTIME)};

const files = buildActionFiles("c_o");
const results: Record<string, string> = {};
const done = (name: string) => (url: string) => {
  results[name] = url;
  if (Object.keys(results).length === 2) {
    process.stdout.write(JSON.stringify({ probe: "results", ...results }) + "\\n");
    process.exit(0);
  }
};
files.externalUrl("file_a").then(done("a"), (e) => console.log(JSON.stringify({ probe: "error", message: String(e) })));
files.externalUrl("file_b").then(done("b"), (e) => console.log(JSON.stringify({ probe: "error", message: String(e) })));
setTimeout(() => process.exit(2), 3000);
`;

test("each file op is settled only by the reply with its own op_id", async () => {
  const pending: Record<string, any>[] = [];
  const frames = await runProbe(ORDER_SCRIPT, (frame, send) => {
    if (frame.type !== "files_op") return;
    pending.push(frame);
    if (pending.length < 2) return;
    const [a, b] = pending;
    // A late reply for an op nobody waits for any more: ignored.
    send({ type: "result", call_id: "c_o", op_id: "c_o#0", data: { url: "https://stale" } });
    // A reply with only the call id: matches no op, so it settles neither.
    send({ type: "result", call_id: "c_o", data: { url: "https://no-op-id" } });
    // The second op's reply first, then the first's.
    send({ type: "result", call_id: "c_o", op_id: b.op_id, data: { url: `https://${b.file_id}` } });
    send({ type: "result", call_id: "c_o", op_id: a.op_id, data: { url: `https://${a.file_id}` } });
  });
  const ops = frames.filter((f) => f.type === "files_op");
  expect(ops).toHaveLength(2);
  expect(ops[0].op_id).not.toBe(ops[1].op_id);
  expect(frames.find((f) => f.probe === "results")).toEqual({
    probe: "results",
    a: "https://file_a",
    b: "https://file_b",
  });
});

test("a file URL's ttlSecs is a whole number, capped before it is sent", () => {
  expect(fileUrlTtl("t", undefined, 100)).toBeUndefined();
  expect(fileUrlTtl("t", null, 100)).toBeUndefined();
  expect(fileUrlTtl("t", 30, 100)).toBe(30);
  expect(fileUrlTtl("t", 1e20, 100)).toBe(100);
  for (const bad of [1.5, 0, -5, Number.NaN, Number.POSITIVE_INFINITY, "60" as unknown as number]) {
    let code: string | undefined;
    try {
      fileUrlTtl("t", bad, 100);
    } catch (e) {
      code = (e as { code?: string }).code;
    }
    expect(code).toBe("INVALID_ARGS");
  }
});

const TTL_SCRIPT = `
import { buildActionFiles } from ${JSON.stringify(RUNTIME)};

const files = buildActionFiles("c_t");
const report = (probe: string) => (e: { code?: string }) =>
  process.stdout.write(JSON.stringify({ probe, code: e.code }) + "\\n");
await files.externalUrl("file_x", { ttlSecs: 1.5 }).catch(report("external"));
await files.signedUrl("file_x", { ttlSecs: 1.5 }).catch(report("signed"));
files.externalUrl("file_y", { ttlSecs: 30 * 86400 }).catch(() => {});
setTimeout(() => process.exit(0), 300);
`;

test("a bad ttlSecs fails in the function and a long one is sent capped", async () => {
  const frames = await runProbe(TTL_SCRIPT, () => {});
  expect(frames.find((f) => f.probe === "external")).toEqual({ probe: "external", code: "INVALID_ARGS" });
  expect(frames.find((f) => f.probe === "signed")).toEqual({ probe: "signed", code: "INVALID_ARGS" });
  // Only the valid call reached the host, at the 7-day cap.
  const sent = frames.filter((f) => f.type === "files_op" || f.type === "sign_file_url");
  expect(sent).toHaveLength(1);
  expect(sent[0]).toMatchObject({ op: "external_url", file_id: "file_y", ttl_secs: 7 * 86400 });
});

const LEGACY_STORE_SCRIPT = `
import { buildActionFiles } from ${JSON.stringify(RUNTIME)};

const stored = await buildActionFiles("c_legacy").store("hello bytes", {
  name: "photo.jpg",
  contentType: "image/jpeg",
  public: true,
});
process.stdout.write(JSON.stringify({ probe: "stored", stored }) + "\\n");
process.exit(0);
`;

test("ctx.files.store resolves when a legacy host replies without echoing op_id", async () => {
  const frames = await runProbe(
    LEGACY_STORE_SCRIPT,
    (frame, send) => {
      if (frame.type !== "files_op" || frame.op !== "store") return;
      // Simulate a pre-0.22.96 host that saves the file and replies with call_id only.
      send({
        type: "result",
        call_id: "c_legacy",
        data: { id: "asset_1", url: "https://cdn.example.com/photo.jpg", size: 11 },
      });
    },
    {},
  );
  expect(frames.find((f) => f.probe === "stored")).toEqual({
    probe: "stored",
    stored: { id: "asset_1", url: "https://cdn.example.com/photo.jpg", size: 11 },
  });
});

const LEGACY_CONCURRENT_SCRIPT = `
import { buildActionFiles } from ${JSON.stringify(RUNTIME)};

const files = buildActionFiles("c_two");
const [info, url] = await Promise.all([files.info("one"), files.signedUrl("two")]);
process.stdout.write(JSON.stringify({ probe: "results", info, url }) + "\\n");
process.exit(0);
`;

test("on a host that does not echo op_id, the files ops of a call run one at a time", async () => {
  let inFlight = 0;
  let most = 0;
  const frames = await runProbe(
    LEGACY_CONCURRENT_SCRIPT,
    (frame, send) => {
      if (frame.type !== "files_op" && frame.type !== "sign_file_url") return;
      inFlight += 1;
      most = Math.max(most, inFlight);
      // The host answers with the call id only.
      const data = frame.type === "files_op" ? { id: frame.file_id, size: 1 } : `https://signed/${frame.file_id}`;
      setTimeout(() => {
        inFlight -= 1;
        send({ type: "result", call_id: "c_two", data });
      }, 20);
    },
    {},
  );
  expect(frames.find((f) => f.type === "files_op")?.op_id).toBeUndefined();
  expect(most).toBe(1);
  expect(frames.find((f) => f.probe === "results")).toEqual({
    probe: "results",
    info: { id: "one", size: 1 },
    url: "https://signed/two",
  });
});

const LEGACY_TIMEOUT_SCRIPT = `
import { buildActionFiles } from ${JSON.stringify(RUNTIME)};

// The RPC safety net is 60s; here it fires after 50 ms.
const realSetTimeout = globalThis.setTimeout;
globalThis.setTimeout = ((fn, ms, ...rest) => realSetTimeout(fn, ms >= 60000 ? 50 : ms, ...rest)) as typeof setTimeout;

const files = buildActionFiles("c_late");
const settle = (p) => p.then((data) => ({ data }), (e) => ({ error: e.code ?? String(e) }));
const first = await settle(files.info("one"));
const second = await settle(files.info("two"));
await new Promise((r) => realSetTimeout(r, 300));
process.stdout.write(JSON.stringify({ probe: "results", first, second }) + "\\n");
process.exit(0);
`;

test("on a host that does not echo op_id, a late reply to a timed-out files op does not settle the next op", async () => {
  const sent: string[] = [];
  const frames = await runProbe(
    LEGACY_TIMEOUT_SCRIPT,
    (frame, send) => {
      if (frame.type !== "files_op") return;
      sent.push(frame.file_id);
      // The host answers with the call id only, after the op timed out.
      setTimeout(() => send({ type: "result", call_id: "c_late", data: { id: frame.file_id } }), 150);
    },
    {},
  );
  expect(frames.find((f) => f.probe === "results")).toEqual({
    probe: "results",
    first: { error: expect.stringContaining("timed out") },
    second: { error: "RPC_TIMED_OUT" },
  });
  expect(sent).toEqual(["one"]);
});
