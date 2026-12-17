import { beforeEach, describe, expect, mock, test } from "bun:test";
import * as realToast from "@/components/ui/toast";

// Record each toast. The rest of the module stays real.
const shown: [string, string | undefined][] = [];
mock.module("@/components/ui/toast", () => ({
  ...realToast,
  toast: (title: string, options?: { description?: string }) => shown.push([title, options?.description]),
}));
const { saveThenRefresh } = await import("../lib/save-then-refresh");
beforeEach(() => {
  shown.length = 0;
});

describe("saveThenRefresh", () => {
  test("a failed refresh does not fail a write that succeeded", async () => {
    const write = mock(async () => "id-1");
    const refresh = mock(async () => {
      throw new Error("offline");
    });
    expect(await saveThenRefresh("The invoice did not save", write, refresh, "INV-001 is saved")).toBe("id-1");
    expect(write).toHaveBeenCalledTimes(1);
    expect(refresh).toHaveBeenCalledTimes(1);
  });

  test("a failed write throws and skips the refresh", async () => {
    const refresh = mock(async () => {});
    await expect(
      saveThenRefresh("The invoice did not save", async () => Promise.reject(new Error("no")), refresh, "INV-001 is saved"),
    ).rejects.toThrow("no");
    expect(refresh).not.toHaveBeenCalled();
  });

  test("a failed refresh is in the one message that confirms the save", async () => {
    await saveThenRefresh("The invoice did not save", async () => "id-1", async () => Promise.reject(new Error("offline")), "INV-001 is saved");
    expect(shown).toEqual([["INV-001 is saved", "The list did not refresh. Reload the page."]]);
  });

  test("a refresh that throws before it returns a promise is a failed refresh", async () => {
    const refresh = () => {
      throw new Error("offline");
    };
    expect(await saveThenRefresh("The invoice did not save", async () => "id-1", refresh, "INV-001 is saved")).toBe("id-1");
    expect(shown).toEqual([["INV-001 is saved", "The list did not refresh. Reload the page."]]);
  });

  test("a refreshed list confirms the save alone", async () => {
    await saveThenRefresh("The invoice did not save", async () => "id-1", async () => {}, "INV-001 is saved");
    expect(shown).toEqual([["INV-001 is saved", undefined]]);
  });
});
