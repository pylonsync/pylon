// deliverOutbound calls settleOutbound through ctx.runMutation. The server
// checks those args against settleOutbound's validator (validateArgs), so the
// args deliverOutbound sends must pass it.
import { expect, test } from "bun:test";
import { validateArgs } from "@pylonsync/functions";
import deliverOutbound from "../functions/deliverOutbound";
import settleOutbound from "../functions/settleOutbound";

type Handler = (ctx: unknown, args: Record<string, unknown>) => Promise<any>;
type Validated = { args: Parameters<typeof validateArgs>[1] };

test("a dry-run send settles with args that settleOutbound accepts", async () => {
  const errors: string[] = [];
  const settled: Record<string, unknown>[] = [];
  const ctx = {
    env: { IMESSAGE_DRY_RUN: "1" },
    async runMutation(name: string, args: Record<string, unknown>) {
      if (name === "claimOutbound") {
        return { leaseToken: "lease-1", messages: [{ id: "m1", handle: "+15555550100", text: "hi" }] };
      }
      if (name === "settleOutbound") {
        errors.push(...validateArgs(args, (settleOutbound as unknown as Validated).args).errors);
        settled.push(args);
        return { ok: true };
      }
      return null;
    },
  };
  const result = await (deliverOutbound as unknown as { handler: Handler }).handler(ctx, { conversationId: "c1" });
  expect(settled).toHaveLength(1);
  expect(settled[0]).toMatchObject({ status: "dry_run", externalId: null, error: null });
  expect(errors).toEqual([]);
  expect(result).toMatchObject({ sent: 1 });
});
