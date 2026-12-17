import { describe, expect, test } from "bun:test";
import { validateArgs } from "@pylonsync/functions";
import setTicketState from "../functions/setTicketState";

// The ticket sheet sends `assigneeId: null` when the agent picks "Nobody".
describe("setTicketState arguments", () => {
  test("a null assignee unassigns the ticket", () => {
    expect(validateArgs({ ticketId: "t1", assigneeId: null }, setTicketState.args!)).toEqual({ valid: true, errors: [] });
  });

  test("a null status is rejected", () => {
    expect(validateArgs({ ticketId: "t1", status: null }, setTicketState.args!).valid).toBe(false);
  });
});
