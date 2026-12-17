import { describe, expect, test } from "bun:test";
import { validateArgs } from "@pylonsync/functions";
import updateGeneration from "../functions/_updateGeneration";

// pollGeneration's demo mode finishes a video with `resultUrl: null`: there is
// no placeholder video to show.
describe("_updateGeneration arguments", () => {
  test("a finished generation with no result URL is valid", () => {
    const sent = { id: "g1", status: "done", demo: true, resultUrl: null };
    expect(validateArgs(sent, updateGeneration.args!)).toEqual({ valid: true, errors: [] });
  });

  test("a null status is rejected", () => {
    expect(validateArgs({ id: "g1", status: null }, updateGeneration.args!).valid).toBe(false);
  });
});
