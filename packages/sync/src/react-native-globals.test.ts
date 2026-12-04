// React Native defines a global `window` with no event methods and no
// `document`. The engine and the multi-tab broker must start and stop there
// without touching listener methods, and still attach them in a browser.
import { afterEach, expect, test } from "bun:test";
import { SyncEngine, type ReplicaPersistence } from "./index";

class Mem implements ReplicaPersistence {
  async open() {}
  async loadSnapshot() {
    return { entities: {}, cursor: null, hadCache: false };
  }
  async loadIdentity() {
    return null;
  }
  async saveIdentity() {
    return true;
  }
  async saveCursor() {
    return true;
  }
  async saveRow() {
    return true;
  }
  async deleteRow() {
    return true;
  }
  async clear() {
    return true;
  }
}

const g = globalThis as any;
const saved = {
  window: Object.getOwnPropertyDescriptor(g, "window"),
  document: Object.getOwnPropertyDescriptor(g, "document"),
  fetch: g.fetch,
  BroadcastChannel: g.BroadcastChannel,
};

function setGlobal(name: "window" | "document", value: unknown) {
  Object.defineProperty(g, name, { value, configurable: true, writable: true });
}
function unsetGlobal(name: "window" | "document") {
  delete g[name];
}

afterEach(() => {
  for (const k of ["window", "document"] as const) {
    if (saved[k]) Object.defineProperty(g, k, saved[k]!);
    else delete g[k];
  }
  g.fetch = saved.fetch;
  g.BroadcastChannel = saved.BroadcastChannel;
});

// React Native has no BroadcastChannel, so the multi-tab broker stays off
// unless a test puts it back.
function engine(keepBroadcastChannel = false) {
  if (!keepBroadcastChannel) delete g.BroadcastChannel;
  g.fetch = () => Promise.reject(new TypeError("offline"));
  return new SyncEngine({
    baseUrl: "http://probe.invalid",
    transport: "poll",
    persistence: new Mem(),
    appName: "rn-probe",
  });
}

async function lifecycle(keepBroadcastChannel = false) {
  const e = engine(keepBroadcastChannel);
  await e.start();
  e.stop();
  await e.start();
  e.stop();
}

test("rn: window without listener methods, no document", async () => {
  setGlobal("window", {});
  unsetGlobal("document");
  await lifecycle();
});

test("rn: window and document both without listener methods", async () => {
  setGlobal("window", {});
  setGlobal("document", {});
  await lifecycle();
});

test("rn: window has addEventListener but no removeEventListener", async () => {
  setGlobal("window", { addEventListener() {} });
  unsetGlobal("document");
  await lifecycle();
});

test("rn: document has addEventListener but no removeEventListener", async () => {
  setGlobal("window", {});
  setGlobal("document", { addEventListener() {}, visibilityState: "visible" });
  await lifecycle();
});

test("browser: listeners are still attached and removed", async () => {
  const added: string[] = [];
  const removed: string[] = [];
  const target = () => ({
    addEventListener: (t: string) => added.push(t),
    removeEventListener: (t: string) => removed.push(t),
    visibilityState: "visible",
    location: { origin: "http://localhost", protocol: "http:" },
  });
  setGlobal("window", target());
  setGlobal("document", target());
  const e = engine();
  await e.start();
  expect(added).toContain("online");
  expect(added).toContain("visibilitychange");
  e.stop();
  expect(removed).toContain("online");
  expect(removed).toContain("visibilitychange");
});

test("rn: with a BroadcastChannel polyfill the multi-tab broker starts too", async () => {
  setGlobal("window", {});
  unsetGlobal("document");
  await lifecycle(true);
});
