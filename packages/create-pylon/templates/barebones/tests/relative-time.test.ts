import { expect, test } from "bun:test";
import { relativeTime } from "../lib/relative-time";

// Local times, so the tests pass in every time zone.
const now = new Date(2026, 2, 12, 15, 30); // Thu Mar 12 2026, 15:30
const at = (year: number, month: number, day: number, hour = 0, minute = 0) =>
  new Date(year, month, day, hour, minute).toISOString();

test("less than a minute is Just now, and so is a time in the future", () => {
  expect(relativeTime(at(2026, 2, 12, 15, 30), now)).toBe("Just now");
  expect(relativeTime(at(2026, 2, 12, 16, 0), now)).toBe("Just now");
});

test("minutes, then hours on the same day", () => {
  expect(relativeTime(at(2026, 2, 12, 15, 28), now)).toBe("2 min ago");
  expect(relativeTime(at(2026, 2, 12, 14, 29), now)).toBe("1 hour ago");
  expect(relativeTime(at(2026, 2, 12, 1, 0), now)).toBe("14 hours ago");
});

test("the day before is Yesterday, by the calendar", () => {
  expect(relativeTime(at(2026, 2, 11, 23, 59), now)).toBe("Yesterday");
  const justAfterMidnight = new Date(2026, 2, 13, 0, 10);
  // 70 minutes ago, but on the day before.
  expect(relativeTime(at(2026, 2, 12, 23, 0), justAfterMidnight)).toBe("Yesterday");
});

test("a weekday in the last week, then a date", () => {
  expect(relativeTime(at(2026, 2, 9, 9, 0), now)).toBe("Monday");
  expect(relativeTime(at(2026, 2, 5, 9, 0), now)).toBe("Mar 5");
  expect(relativeTime(at(2025, 11, 24, 9, 0), now)).toBe("Dec 24, 2025");
});

test("a missing or bad time gives an empty string", () => {
  expect(relativeTime(null, now)).toBe("");
  expect(relativeTime("not a date", now)).toBe("");
});
