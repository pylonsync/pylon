// Which error texts reach the caller of a function and the visitor of a page.
// The real runtime runs in a child process and the test answers its requests.
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { hasPublicMessage, hostError } from "./error-text";

const RUNTIME = join(import.meta.dir, "runtime.ts");
const REFERENCE = /Reference: ([0-9a-f]{8})/;

const FILES: Record<string, string> = {
  "functions/fail.ts": `
export default {
  type: "mutation",
  handler: async (ctx, { how }) => {
    if (how === "ctx.error") throw ctx.error("SLUG_TAKEN", "slug taken");
    if (how === "own code") throw Object.assign(new Error("card declined"), { code: "CARD_DECLINED" });
    if (how === "plain") throw new Error("secret plain text");
    if (how === "file") await Bun.file("/no/such/secret-file").text();
    if (how === "url") await fetch("secret-not-a-url");
    if (how === "caught") {
      try { await ctx.db.insert("Tag", {}); }
      catch (e) { throw ctx.error("TAKEN", "seen: " + e.message); }
    }
    await ctx.db.insert("Tag", {});
  },
};`,
  "app/page.tsx": `export default async function P({ searchParams }: any) {
  if (searchParams.own) throw Object.assign(new Error("trial ended"), { code: "TRIAL_ENDED" });
  throw new Error("secret page text");
}`,
  "app/error.tsx": `export default function E({ error }: any) { return <p>{error.message}|{error.digest}</p>; }`,
  "app/sitemap.ts": `export default function sitemap() { throw new Error("secret sitemap text"); }`,
};

let dir = "";
let proc: import("bun").Subprocess<"pipe", "pipe", "pipe">;
let log = "";
const frames: any[] = [];
let wake = () => {};

const send = (msg: unknown) => {
  proc.stdin.write(`${JSON.stringify(msg)}\n`);
  proc.stdin.flush();
};
async function frame(pred: (f: any) => boolean): Promise<any> {
  for (;;) {
    const found = frames.find(pred);
    if (found) return found;
    await new Promise<void>((r) => {
      wake = r;
    });
  }
}

beforeAll(async () => {
  dir = mkdtempSync(join(tmpdir(), "pylon-error-text-"));
  symlinkSync(join(import.meta.dir, "..", "node_modules"), join(dir, "node_modules"), "dir");
  for (const [path, source] of Object.entries(FILES)) {
    mkdirSync(join(dir, path, ".."), { recursive: true });
    writeFileSync(join(dir, path), source);
  }
  proc = Bun.spawn([process.execPath, RUNTIME, "./functions"], {
    cwd: dir,
    env: { ...process.env, PYLON_DEV_MODE: "0" },
    stdin: "pipe",
    stdout: "pipe",
    stderr: "pipe",
  });
  (async () => {
    let buffered = "";
    const decoder = new TextDecoder();
    for await (const chunk of proc.stdout) {
      const lines = (buffered + decoder.decode(chunk, { stream: true })).split("\n");
      buffered = lines.pop()!;
      for (const line of lines) {
        if (line.startsWith("{")) frames.push(JSON.parse(line));
      }
      wake();
    }
  })();
  (async () => {
    const decoder = new TextDecoder();
    for await (const chunk of proc.stderr) log += decoder.decode(chunk, { stream: true });
  })();
  await frame((f) => f.type === "ready");
});

afterAll(() => {
  proc.kill();
  rmSync(dir, { recursive: true, force: true });
});

let calls = 0;
async function fail(how: string, answer?: { code: string; message: string }) {
  const call_id = `c${++calls}`;
  send({
    type: "call",
    call_id,
    fn_name: "fail",
    fn_type: "mutation",
    args: { how },
    auth: { user_id: "u1", is_admin: false },
  });
  if (answer) {
    const request = await frame((f) => f.type === "db" && f.call_id === call_id);
    send({ type: "result", call_id, op_id: request.op_id, error: answer });
  }
  return await frame((f) => f.type === "error" && f.call_id === call_id);
}

async function render(component: string, searchParams: Record<string, string> = {}) {
  const call_id = `c${++calls}`;
  send({
    type: "render_route",
    call_id,
    component,
    layouts: [],
    route_path: "/",
    url: "/",
    host: "app.example",
    params: {},
    search_params: searchParams,
    headers: {},
    cookies: {},
    auth: {},
    session_present: false,
  });
  await frame((f) => f.type === "render_done" && f.call_id === call_id);
  return frames
    .filter((f) => f.type === "render_chunk" && f.call_id === call_id)
    .map((f) => Buffer.from(f.data, "base64").toString("utf8"))
    .join("");
}

const expectHidden = async (text: string, secret: string) => {
  expect(text).not.toContain(secret);
  const reference = text.match(REFERENCE)?.[1];
  expect(reference).toBeDefined();
  // The log has the error under the same reference.
  const deadline = Date.now() + 2000;
  while (!log.includes(reference!) && Date.now() < deadline) await Bun.sleep(10);
  expect(log).toContain(`reference ${reference}`);
  expect(log).toContain(secret);
};

describe("a function's error", () => {
  test("keeps its text when the app gave it a code", async () => {
    expect(await fail("ctx.error")).toMatchObject({ code: "SLUG_TAKEN", message: "slug taken" });
    expect(await fail("own code")).toMatchObject({ code: "CARD_DECLINED", message: "card declined" });
  });

  test("hides the text of a failed database operation and keeps the code", async () => {
    const error = await fail("db", { code: "UPDATE_FAILED", message: "secret column in Tag" });
    expect(error.code).toBe("UPDATE_FAILED");
    await expectHidden(error.message, "secret column");
  });

  test("says that a value exists, without the column", async () => {
    const error = await fail("db", {
      code: "INSERT_FAILED",
      message: "UNIQUE constraint failed: Tag.secretSlug",
    });
    expect(error.code).toBe("INSERT_FAILED");
    expect(error.message).toStartWith("A row with this value already exists.");
    await expectHidden(error.message, "secretSlug");
  });

  test("the handler itself reads the database text", async () => {
    const error = await fail("caught", { code: "INSERT_FAILED", message: "UNIQUE constraint failed" });
    expect(error).toMatchObject({ code: "TAKEN", message: "seen: UNIQUE constraint failed" });
  });

  test("keeps the text of a refusal by the host", async () => {
    expect(await fail("db", { code: "POLICY_DENIED", message: "not allowed" })).toMatchObject({
      code: "POLICY_DENIED",
      message: "not allowed",
    });
  });

  test("hides system errors and errors without a code", async () => {
    const file = await fail("file");
    expect(file.code).toBe("ENOENT");
    await expectHidden(file.message, "secret-file");
    const url = await fail("url");
    expect(url.message).toMatch(REFERENCE);
    const plain = await fail("plain");
    expect(plain.code).toBe("HANDLER_ERROR");
    await expectHidden(plain.message, "secret plain text");
  });
});

describe("a page's error", () => {
  test("error.tsx gets a fixed text and a digest that is in the log", async () => {
    const html = await render("app/page");
    await expectHidden(html, "secret page text");
    const digest = html.match(REFERENCE)![1];
    expect(html).toContain(`-->${digest}</p>`);
  });

  test("error.tsx gets the text of an error with the app's own code", async () => {
    expect(await render("app/page", { own: "1" })).toContain("trial ended");
  });

  test("a data route answers with a fixed text", async () => {
    await expectHidden(await render("app/sitemap"), "secret sitemap text");
  });
});

test("only database requests hide a *_FAILED text", () => {
  expect(hasPublicMessage(hostError("send_email", "EMAIL_SEND_FAILED", "bad address"))).toBe(true);
  expect(hasPublicMessage(hostError("db", "INSERT_FAILED", "x"))).toBe(false);
  expect(hasPublicMessage(hostError("services_op", "SQLITE_BUSY", "x"))).toBe(false);
});
