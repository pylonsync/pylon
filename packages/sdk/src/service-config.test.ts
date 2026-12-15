/**
 * `service({...})` and `buildManifest({ services })`: services reach the
 * manifest as written, and a value the host cannot deploy fails when app.ts
 * runs.
 */
import { expect, test } from "bun:test";
import { buildManifest, entity, field, service } from "./index";

const base = {
  name: "t",
  version: "0",
  entities: [entity("Doc", { title: field.string() })],
  routes: [],
};

const worker = {
  name: "worker",
  dir: "services/worker",
  start: "uvicorn app:app --port 8080",
  urlEnv: "WORKER_URL",
};

test("services are copied into the manifest", () => {
  const full = service({
    ...worker,
    setup: "uv sync --frozen",
    port: 9000,
    healthPath: "/health",
    tokenEnv: "WORKER_TOKEN",
    env: ["MAPS_KEY"],
    vars: { LOG_LEVEL: "info" },
    allowHosts: ["api.example.com", "*.example.org"],
    memoryMb: 4096,
    keepAwake: true,
  });
  expect(buildManifest({ ...base, services: [full] }).services).toEqual([full]);
  expect("services" in buildManifest(base)).toBe(false);
});

test("bad services throw", () => {
  expect(() => service({ ...worker, name: "Worker" })).toThrow("name must start");
  expect(() => service({ ...worker, dir: "../worker" })).toThrow("relative to the app root");
  expect(() => service({ ...worker, dir: "/srv/worker" })).toThrow("relative to the app root");
  expect(() => service({ ...worker, dir: "." })).toThrow("below the app root");
  expect(() => service({ ...worker, start: " " })).toThrow("start must be a non-empty command");
  expect(() => service({ ...worker, setup: "a\rb" })).toThrow("carriage return");
  expect(() => service({ ...worker, port: 80 })).toThrow("port");
  expect(() => service({ ...worker, healthPath: "health" })).toThrow("healthPath");
  expect(() => service({ ...worker, urlEnv: "worker-url" })).toThrow("urlEnv");
  expect(() => service({ ...worker, urlEnv: "PORT" })).toThrow("the host sets it");
  expect(() => service({ ...worker, tokenEnv: "WORKER_URL" })).toThrow("must differ");
  expect(() => service({ ...worker, tokenEnv: "T", env: ["T"] })).toThrow("T is set twice");
  expect(() => service({ ...worker, env: ["A"], vars: { A: "1" } })).toThrow("A is set twice");
  expect(() => service({ ...worker, vars: { A: 1 as never } })).toThrow("vars.A");
  expect(() => service({ ...worker, allowHosts: ["https://example.com"] })).toThrow("allowHosts");
  expect(() => service({ ...worker, allowHosts: ["*"] })).toThrow("allowHosts");
  expect(() => service({ ...worker, memoryMb: 64 })).toThrow("memoryMb");
  expect(() => service({ ...worker, keepAwake: "yes" as never })).toThrow("keepAwake");
});

test("services must not collide", () => {
  expect(() => buildManifest({ ...base, services: [worker, worker] })).toThrow('two services are named "worker"');
  expect(() => buildManifest({ ...base, services: [worker, { ...worker, name: "b" }] })).toThrow("WORKER_URL");
  const nine = Array.from({ length: 9 }, (_, i) => ({ ...worker, name: `s${i}`, urlEnv: `S${i}_URL` }));
  expect(() => buildManifest({ ...base, services: nine })).toThrow("up to 8 services");
});

const editor = {
  name: "editor",
  dir: "services/editor",
  start: "bun run server.ts",
  per: "Doc",
  maxInstances: 500,
};

test("a service with per reaches the manifest as written", () => {
  const full = service({
    ...editor,
    setup: "bun install",
    healthPath: "/health",
    deleteAfterIdleDays: 30,
    env: ["MAPS_KEY"],
    vars: { LOG_LEVEL: "info" },
    allowHosts: ["api.example.com"],
    memoryMb: 1024,
    port: 9000,
  });
  expect(buildManifest({ ...base, services: [full, worker] }).services).toEqual([full, worker]);
  expect(() => service({ ...editor, maxInstances: 1 })).not.toThrow();
  expect(() => service({ ...editor, maxInstances: 10_000, deleteAfterIdleDays: 3650 })).not.toThrow();
});

test("a service with per refuses the fields of a shared service", () => {
  expect(() => service({ ...editor, urlEnv: "EDITOR_URL" })).toThrow("a service with per cannot have urlEnv");
  expect(() => service({ ...editor, tokenEnv: "EDITOR_TOKEN" })).toThrow("a service with per cannot have tokenEnv");
  expect(() => service({ ...editor, keepAwake: true })).toThrow("a service with per cannot have keepAwake");
  expect(() => service({ ...editor, keepAwake: false })).toThrow("a service with per cannot have keepAwake");
});

test("a service with per needs maxInstances", () => {
  const { maxInstances: _, ...bare } = editor;
  for (const bad of [undefined, 0, 10_001, 1.5, "500" as never]) {
    expect(() => service({ ...bare, maxInstances: bad })).toThrow("needs maxInstances, an integer from 1 to 10000");
  }
});

test("deleteAfterIdleDays is an integer from 1 to 3650", () => {
  for (const bad of [0, 3651, 2.5, "30" as never]) {
    expect(() => service({ ...editor, deleteAfterIdleDays: bad })).toThrow("deleteAfterIdleDays must be an integer");
  }
});

test("per names an entity of the app", () => {
  expect(() => service({ ...editor, per: "" })).toThrow("per must be the name of an entity");
  expect(() => service({ ...editor, per: 1 as never })).toThrow("per must be the name of an entity");
  expect(() => buildManifest({ ...base, services: [{ ...editor, per: "Film" }] })).toThrow(
    'service "editor": per names "Film", which is not an entity of this app',
  );
});

test("a service with per cannot set the variables the host sets on an instance", () => {
  expect(() => service({ ...editor, env: ["PYLON_SERVICE_TOKEN"] })).toThrow("the host sets it");
  expect(() => service({ ...editor, vars: { PYLON_SERVICE_DATA_DIR: "/data" } })).toThrow("the host sets it");
  expect(() => service({ ...worker, vars: { PYLON_SERVICE_KEY: "k" } })).not.toThrow();
});

test("a shared service refuses the fields of per and needs urlEnv", () => {
  expect(() => service({ ...worker, maxInstances: 5 })).toThrow("maxInstances needs per");
  expect(() => service({ ...worker, deleteAfterIdleDays: 30 })).toThrow("deleteAfterIdleDays needs per");
  const { urlEnv: _, ...noUrl } = worker;
  expect(() => service(noUrl)).toThrow("urlEnv must be an environment variable name");
});
