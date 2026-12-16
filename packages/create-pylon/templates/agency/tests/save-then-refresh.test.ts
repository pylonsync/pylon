import { describe, expect, mock, test } from "bun:test";
import { saveThenRefresh } from "../lib/save-then-refresh";

describe("saveThenRefresh", () => {
  test("a failed refresh does not fail a write that succeeded", async () => {
    const write = mock(async () => "id-1");
    const refresh = mock(async () => {
      throw new Error("offline");
    });
    expect(await saveThenRefresh("The invoice did not save", write, refresh)).toBe("id-1");
    expect(write).toHaveBeenCalledTimes(1);
    expect(refresh).toHaveBeenCalledTimes(1);
  });

  test("a failed write throws and skips the refresh", async () => {
    const refresh = mock(async () => {});
    await expect(
      saveThenRefresh("The invoice did not save", async () => Promise.reject(new Error("no")), refresh),
    ).rejects.toThrow("no");
    expect(refresh).not.toHaveBeenCalled();
  });
});
