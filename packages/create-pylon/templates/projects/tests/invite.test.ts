import { expect, test } from "bun:test";
import inviteTeammate from "../functions/inviteTeammate";
import { isEmail } from "../lib/team";

type Handler = (ctx: unknown, args: Record<string, unknown>) => Promise<any>;
const run = (def: unknown, ctx: unknown, args: Record<string, unknown>) =>
  (def as { handler: Handler }).handler(ctx, args);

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

test("inviteTeammate locks the email before it checks for a member or an invite", async () => {
  const log: string[] = [];
  const ctx = {
    auth: { userId: "u1" },
    db: {
      async advisoryLock(key: string) {
        log.push(`lock ${key}`);
      },
      async query(entity: string) {
        log.push(`query ${entity}`);
        return [];
      },
      unsafe: {
        async insert(entity: string) {
          log.push(`insert ${entity}`);
          return "invite_1";
        },
      },
    },
    error: (code: string, message: string) => Object.assign(new Error(message), { code }),
  };
  const result = await run(inviteTeammate, ctx, { email: " Sam@Company.com " });
  expect(result.status).toBe("invited");
  expect(log).toEqual([
    "lock invite:sam@company.com",
    "query User",
    "query Invite",
    "insert Invite",
  ]);
});
