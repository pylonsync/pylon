// The relay that `pylon add analytics` writes into an app: it type-checks in
// a strict project, and it sends the visitor's address and location.
import { afterAll, afterEach, beforeAll, expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import ts from "typescript";

const SOURCE = resolve(import.meta.dir, "../../../crates/cli/src/commands/add/ingestEvent.ts");
const BODY = '{"site":"s","path":"/","field the relay does not declare":1}';
const ANSWER = { ok: true, visitorId: "v1" };

type Relay = { handler: (ctx: unknown, args: unknown) => Promise<unknown> };

const realFetch = globalThis.fetch;
let app: string;
let relay: Relay;

beforeAll(async () => {
  app = mkdtempSync(join(tmpdir(), "pylon-analytics-relay-"));
  mkdirSync(join(app, "functions"));
  writeFileSync(join(app, "functions/ingestEvent.ts"), readFileSync(SOURCE));
  writeFileSync(
    join(app, "tsconfig.json"),
    JSON.stringify({
      compilerOptions: {
        target: "ES2022",
        module: "ES2022",
        moduleResolution: "bundler",
        strict: true,
        noUncheckedIndexedAccess: true,
        skipLibCheck: true,
        noEmit: true,
        typeRoots: [resolve(import.meta.dir, "../node_modules"), resolve(import.meta.dir, "../../../node_modules")],
        types: ["bun-types"],
        paths: { "@pylonsync/functions": [resolve(import.meta.dir, "index.ts")] },
      },
      include: ["functions"],
    }),
  );
  relay = (await import(join(app, "functions/ingestEvent.ts"))).default;
});
afterAll(() => rmSync(app, { recursive: true, force: true }));
afterEach(() => {
  globalThis.fetch = realFetch;
});

/** Relay one visit. Returns the answer and the request that left the app. */
async function visit(headers: Record<string, string>, clientIp: string | null) {
  const sent: Request[] = [];
  globalThis.fetch = (async (url: string, init: RequestInit) => {
    // Request refuses the header values that fetch refuses.
    sent.push(new Request(url, init));
    return Response.json(ANSWER);
  }) as unknown as typeof fetch;
  const answer = await relay.handler({ request: { headers, rawBody: BODY, clientIp } }, {});
  expect(sent).toHaveLength(1);
  const request = sent[0]!;
  return { answer, request, body: await request.text(), headers: Object.fromEntries(request.headers) };
}

test("the relay type-checks in a strict project", () => {
  const config = ts.getParsedCommandLineOfConfigFile(join(app, "tsconfig.json"), {}, {
    ...ts.sys,
    onUnRecoverableConfigFileDiagnostic: (d) => {
      throw new Error(ts.flattenDiagnosticMessageText(d.messageText, "\n"));
    },
  })!;
  const program = ts.createProgram(config.fileNames, config.options);
  const relayFile = program.getSourceFiles().filter((f) => f.fileName.endsWith("functions/ingestEvent.ts"));
  expect(relayFile).toHaveLength(1);
  const problems = [...program.getGlobalDiagnostics(), ...ts.getPreEmitDiagnostics(program, relayFile[0])];
  expect(problems.map((d) => ts.flattenDiagnosticMessageText(d.messageText, "\n"))).toEqual([]);
}, 60_000);

test("a visit through Cloudflare", async () => {
  const { answer, request, body, headers } = await visit(
    {
      "user-agent": "Browser/1",
      cookie: "session=secret",
      "cf-connecting-ip": "203.0.113.7",
      "x-forwarded-for": "203.0.113.7, 172.70.0.1",
      "cf-ipcountry": "US",
      "cf-region-code": "TX",
      "cf-ipcity": "Dallas",
      "cf-iplatitude": "32.78",
      "cf-iplongitude": "-96.80",
    },
    "203.0.113.7",
  );
  expect(request.url).toBe("https://analytics.stack0.dev/api/fn/ingestEvent");
  expect(request.method).toBe("POST");
  expect(headers).toEqual({
    "content-type": "application/json",
    "user-agent": "Browser/1",
    "x-forwarded-for": "203.0.113.7, 172.70.0.1",
    "x-stack0-visitor-ip": "203.0.113.7",
    "x-stack0-visitor-country": "US",
    "x-stack0-visitor-region": "TX",
    "x-stack0-visitor-city": "Dallas",
    "x-stack0-visitor-latitude": "32.78",
    "x-stack0-visitor-longitude": "-96.80",
  });
  expect(body).toBe(BODY);
  expect(answer).toEqual(ANSWER);
});

test("a visit through Vercel: its location, with the city as Vercel encodes it", async () => {
  const { headers } = await visit(
    {
      "x-vercel-ip-country": "BR",
      "x-vercel-ip-country-region": "SP",
      "x-vercel-ip-city": "S%C3%A3o%20Paulo",
      "x-vercel-ip-latitude": "-23.55",
      "x-vercel-ip-longitude": "-46.63",
      "cf-ipcountry": "US",
      "cf-ipcity": "Ashburn",
    },
    "198.51.100.4",
  );
  expect(headers).toEqual({
    "content-type": "application/json",
    "x-stack0-visitor-ip": "198.51.100.4",
    "x-stack0-visitor-country": "BR",
    "x-stack0-visitor-region": "SP",
    "x-stack0-visitor-city": "S%C3%A3o%20Paulo",
    "x-stack0-visitor-latitude": "-23.55",
    "x-stack0-visitor-longitude": "-46.63",
  });
});

test("without location headers only the address goes along", async () => {
  const { headers } = await visit({}, "203.0.113.9");
  expect(headers).toEqual({ "content-type": "application/json", "x-stack0-visitor-ip": "203.0.113.9" });
});

test.each([
  ["Łódź", "%C5%81%C3%B3d%C5%BA"],
  ["Montréal", "Montr%C3%A9al"],
])("the city %s is percent-encoded", async (city, encoded) => {
  const { headers } = await visit({ "cf-ipcountry": "PL", "cf-ipcity": city }, "203.0.113.9");
  expect(headers["x-stack0-visitor-city"]).toBe(encoded);
});

test("an IPv6 address arrives unchanged", async () => {
  const { headers } = await visit({}, "2001:db8::7");
  expect(headers["x-stack0-visitor-ip"]).toBe("2001:db8::7");
});

test("a visitor cannot set the address or the location headers of Analytics", async () => {
  const forged = {
    "x-stack0-visitor-ip": "192.0.2.66",
    "x-stack0-visitor-country": "KP",
    "cf-connecting-ip": "192.0.2.66",
    "fly-client-ip": "192.0.2.66",
  };
  expect((await visit(forged, "203.0.113.9")).headers).toEqual({
    "content-type": "application/json",
    "x-stack0-visitor-ip": "203.0.113.9",
  });
  expect((await visit(forged, null)).headers).toEqual({ "content-type": "application/json" });
});

test("a failed request to Analytics gives an empty answer", async () => {
  globalThis.fetch = (async () => {
    throw new Error("offline");
  }) as unknown as typeof fetch;
  expect(await relay.handler({ request: { headers: {}, rawBody: BODY, clientIp: null } }, {})).toEqual({});
});
