import { expect, test } from "bun:test";
import { knownKind, relativeTime } from "../lib/studio";

const now = Date.parse("2026-09-26T12:00:00Z");

test("relativeTime reads seconds, minutes, hours, and days", () => {
  expect(relativeTime("2026-09-26T11:59:30Z", now)).toBe("just now");
  expect(relativeTime("2026-09-26T11:55:00Z", now)).toBe("5m ago");
  expect(relativeTime("2026-09-26T09:00:00Z", now)).toBe("3h ago");
  expect(relativeTime("2026-09-24T12:00:00Z", now)).toBe("2d ago");
  expect(relativeTime("not a date", now)).toBe("");
});

test("knownKind keeps audio and video and reads anything else as an image", () => {
  expect(knownKind("audio")).toBe("audio");
  expect(knownKind("video")).toBe("video");
  expect(knownKind("gif")).toBe("image");
});
