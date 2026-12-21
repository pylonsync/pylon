// Tests for the demo signups. Delete this file with the rest of the demo code
// once the waitlist has real signups (see the README).
import { describe, expect, test } from "bun:test";
import { demoDataEnabled, demoSignups } from "../lib/demo";
import { requestDemoSignups } from "../lib/seed-demo";

describe("demoDataEnabled", () => {
  test("needs a `pylon dev` process when PYLON_DEMO_DATA is unset", () => {
    expect(demoDataEnabled({ PYLON_DEV_MODE: "1", PYLON_DEV_WATCH_DIR: "/src/app" })).toBe(true);
    // The Docker base image turns dev mode on by default; without `pylon dev` it must not seed.
    expect(demoDataEnabled({ PYLON_DEV_MODE: "true" })).toBe(false);
    expect(demoDataEnabled({ PYLON_DEV_MODE: "true", PYLON_DEV_WATCH_DIR: "/src/app" })).toBe(true);
    expect(demoDataEnabled({ PYLON_DEV_MODE: "false" })).toBe(false);
    expect(demoDataEnabled({})).toBe(false);
  });
  test("an explicit PYLON_DEMO_DATA wins", () => {
    expect(demoDataEnabled({ PYLON_DEV_MODE: "1", PYLON_DEV_WATCH_DIR: "/src/app", PYLON_DEMO_DATA: "0" })).toBe(false);
    expect(demoDataEnabled({ PYLON_DEV_MODE: "false", PYLON_DEMO_DATA: "1" })).toBe(true);
  });
});

describe("demoSignups", () => {
  const now = Date.parse("2026-09-26T15:00:00Z");
  const rows = demoSignups(now);
  test("unique emails, all in the past 30 days", () => {
    expect(new Set(rows.map((r) => r.email)).size).toBe(rows.length);
    for (const r of rows) {
      const t = Date.parse(r.createdAt);
      expect(t).toBeLessThan(now);
      expect(t).toBeGreaterThan(now - 31 * 86_400_000);
    }
  });
  test("enough rows to fill the chart, stable for a seed", () => {
    expect(rows.length).toBeGreaterThan(120);
    expect(demoSignups(now)).toEqual(rows);
  });
});

test("the demo seed request is quiet once seedDemo is deleted, and reports other failures", async () => {
  const missing = Object.assign(new Error("Function seedDemo is not registered"), { code: "FN_NOT_FOUND" });
  await expect(requestDemoSignups((async () => Promise.reject(missing)) as never)).resolves.toBeUndefined();
  const down = Object.assign(new Error("Server error"), { code: "INTERNAL" });
  await expect(requestDemoSignups((async () => Promise.reject(down)) as never)).rejects.toThrow("Server error");
});
