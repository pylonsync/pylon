import { expect, test } from "bun:test";
import { isEmail } from "../lib/team";

// inviteTeammate's lock order and checks are in tests/access.test.ts.

test("isEmail accepts only addresses that sign-up accepts", () => {
  expect(isEmail("sam@company.com")).toBe(true);
  expect(isEmail(`${"a".repeat(64)}@company.com`)).toBe(true);
  expect(isEmail(`${"a".repeat(65)}@company.com`)).toBe(false);
  expect(isEmail(`${"é".repeat(33)}@company.com`)).toBe(false);
  expect(isEmail(`sam@${"a".repeat(250)}.com`)).toBe(false);
  expect(isEmail("sam@company")).toBe(false);
  expect(isEmail("sam@company..com")).toBe(false);
  expect(isEmail("sam@a@company.com")).toBe(false);
  expect(isEmail("@company.com")).toBe(false);
  expect(isEmail("sam,lee@company.com")).toBe(false);
  expect(isEmail("sam lee@company.com")).toBe(false);
});
