import { expect, mock, test } from "bun:test";
import { WELCOME_KEY, WELCOME_NOTE, createWelcomeOnce } from "../lib/welcome";

function memoryStorage() {
  const map = new Map<string, string>();
  return {
    map,
    getItem: (key: string) => map.get(key) ?? null,
    setItem: (key: string, value: string) => void map.set(key, value),
    removeItem: (key: string) => void map.delete(key),
  };
}
const direct = (task: () => Promise<void>) => task();

test("makes the welcome note once per browser", async () => {
  const storage = memoryStorage();
  const create = mock(async () => "id");
  expect(await createWelcomeOnce({ storage, create, exclusive: direct })).toBe(true);
  // The user deletes it. The list is empty again, and it does not come back.
  expect(await createWelcomeOnce({ storage, create, exclusive: direct })).toBe(false);
  expect(create).toHaveBeenCalledTimes(1);
  expect(create.mock.calls[0][0]).toEqual(WELCOME_NOTE);
  expect(WELCOME_NOTE.pinned).toBe(true);
});

test("a failed insert clears the flag, so the next visit tries again", async () => {
  const storage = memoryStorage();
  const create = mock(async () => {
    throw new Error("offline");
  });
  await expect(createWelcomeOnce({ storage, create, exclusive: direct })).rejects.toThrow("offline");
  expect(storage.map.has(WELCOME_KEY)).toBe(false);
});
