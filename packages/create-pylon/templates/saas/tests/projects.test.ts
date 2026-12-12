import { expect, test } from "bun:test";
import {
  normalizeProjectDescription,
  normalizeProjectName,
  projectDescriptionForUpdate,
} from "../lib/projects";

// Tier 1 (pure logic) — the validation functions/updateProject.ts enforces
// server-side, tested without a running app. Keep decision logic like this in
// lib/ and the handler a thin wrapper, so it's covered here.

test("normalizeProjectName trims and accepts 1–80 chars", () => {
  expect(normalizeProjectName("  Launch  ")).toBe("Launch");
  expect(normalizeProjectName("x")).toBe("x");
  expect(normalizeProjectName("a".repeat(80))).toBe("a".repeat(80));
});

test("normalizeProjectName rejects empty, whitespace-only, and too-long names", () => {
  expect(normalizeProjectName("")).toBeNull();
  expect(normalizeProjectName("   ")).toBeNull();
  expect(normalizeProjectName("a".repeat(81))).toBeNull();
});

test("normalizeProjectDescription trims and caps at 500 characters", () => {
  expect(normalizeProjectDescription("  Ship it  ")).toBe("Ship it");
  expect(normalizeProjectDescription(undefined)).toBe("");
  expect(normalizeProjectDescription("a".repeat(500))).toBe("a".repeat(500));
  expect(normalizeProjectDescription("a".repeat(501))).toBeNull();
});

test("projectDescriptionForUpdate keeps an unchanged long description and limits a new one", () => {
  const old = "a".repeat(800);
  expect(projectDescriptionForUpdate(old, old)).toBe(old);
  expect(projectDescriptionForUpdate(`  ${old} `, old)).toBe(old);
  expect(projectDescriptionForUpdate(`${old}b`, old)).toBeNull();
  expect(projectDescriptionForUpdate("a".repeat(501), null)).toBeNull();
  expect(projectDescriptionForUpdate("  New  ", old)).toBe("New");
  expect(projectDescriptionForUpdate(undefined, old)).toBe("");
});
