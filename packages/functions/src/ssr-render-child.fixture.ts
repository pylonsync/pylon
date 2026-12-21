// Render one page through `handleRenderRoute` in a child process, as the host
// does, and return the response frames. ssr-runtime.ts imports runtime.ts,
// whose main() owns stdin/stdout, so each render needs its own process. The
// child's `db` requests are answered with no rows.

import { mkdirSync, mkdtempSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const SSR_RUNTIME = join(import.meta.dir, "ssr-runtime.ts");
const PKG_NODE_MODULES = join(import.meta.dir, "..", "node_modules");

interface Frame {
  type: string;
  status?: number;
  headers?: Record<string, string>;
  data?: string;
  code?: string;
  message?: string;
}

/** An app with a root layout and `app/page.tsx` = `page`. */
export function makeApp(page: string): string {
  const dir = mkdtempSync(join(tmpdir(), "pylon-ssr-child-"));
  mkdirSync(join(dir, "app"), { recursive: true });
  mkdirSync(join(dir, ".pylon", "client-build"), { recursive: true });
  symlinkSync(PKG_NODE_MODULES, join(dir, "node_modules"), "dir");
  writeFileSync(
    join(dir, "app", "layout.tsx"),
    `export default function Layout({ children }: any) {
  return <html><head><title>t</title></head><body>{children}</body></html>;
}
`,
  );
  writeFileSync(join(dir, "app", "page.tsx"), page);
  writeFileSync(join(dir, ".pylon", "client-build", "entry.js"), "");
  writeFileSync(
    join(dir, ".pylon", "client-build", "manifest.json"),
    JSON.stringify({
      outdir: ".pylon/client-build",
      public_prefix: "/_pylon/build/",
      routes: { "app/page": { file: "entry.js", imports: [], css: [] } },
    }),
  );
  return dir;
}

export interface RenderedPage {
  html: string;
  headers: Record<string, string>;
  /** The parsed `__PYLON_DATA__` blob, or null when there is none. */
  data: any;
}

/** Render `/` of `dir` for `auth`. `devMode` sets PYLON_DEV_MODE; `headers`
 *  are added to the request's. */
export async function renderInChild(
  dir: string,
  auth: { user_id: string | null; is_guest?: boolean; tenant_id?: string | null; roles?: string[] },
  options: { devMode?: boolean; headers?: Record<string, string> } = {},
): Promise<RenderedPage> {
  const msg = {
    type: "render_route",
    call_id: "c1",
    component: "app/page",
    layouts: ["app/layout"],
    route_path: "/",
    url: "/",
    params: {},
    search_params: {},
    headers: { host: "app.test", ...options.headers },
    cookies: {},
    host: "app.test",
    session_present: auth.user_id != null,
    auth: { is_admin: false, tenant_id: null, roles: [], ...auth },
  };
  const probe = `
import { handleRenderRoute } from ${JSON.stringify(SSR_RUNTIME)};
const frames = [];
await handleRenderRoute(${JSON.stringify(msg)}, (m) => frames.push(m));
console.error("FRAMES " + JSON.stringify(frames));
setTimeout(() => process.exit(0), 50);
`;
  const probePath = join(dir, `probe-${Math.random().toString(36).slice(2)}.ts`);
  writeFileSync(probePath, probe);
  const proc = Bun.spawn(["bun", "run", probePath], {
    cwd: dir,
    env: { ...process.env, PYLON_DEV_MODE: options.devMode ? "1" : "0" },
    stdin: "pipe",
    stdout: "pipe",
    stderr: "pipe",
  });
  const answerDb = (async () => {
    const decoder = new TextDecoder();
    let buf = "";
    for await (const chunk of proc.stdout) {
      buf += decoder.decode(chunk);
      let nl: number;
      while ((nl = buf.indexOf("\n")) >= 0) {
        const line = buf.slice(0, nl);
        buf = buf.slice(nl + 1);
        let m: any;
        try {
          m = JSON.parse(line);
        } catch {
          continue;
        }
        if (m.type !== "db") continue;
        proc.stdin.write(
          JSON.stringify({ type: "result", call_id: m.call_id, op_id: m.op_id, data: [] }) + "\n",
        );
        proc.stdin.flush();
      }
    }
  })();
  const err = await new Response(proc.stderr).text();
  const code = await proc.exited;
  await answerDb;
  const line = err.split("\n").find((l) => l.includes("FRAMES "));
  if (code !== 0 || !line) throw new Error(`probe failed (exit ${code})\nstderr: ${err}`);
  const frames = JSON.parse(line.slice(line.indexOf("FRAMES ") + "FRAMES ".length)) as Frame[];
  const failed = frames.find((f) => f.type === "error");
  if (failed) throw new Error(`render failed (${failed.code}): ${failed.message}`);
  const html = frames
    .filter((f) => f.type === "render_chunk")
    .map((f) => Buffer.from(f.data!, "base64").toString("utf8"))
    .join("");
  const start = frames.find((f) => f.type === "response_start");
  const blob = /<script id="__PYLON_DATA__" type="application\/json">(.*?)<\/script>/s.exec(html);
  const data = blob ? JSON.parse(blob[1]!) : null;
  return { html, headers: start?.headers ?? {}, data };
}
