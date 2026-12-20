import { afterEach, expect, test } from "bun:test";
import { act, cleanup, renderHook } from "@testing-library/react";
import { useDemoSeed } from "../lib/use-demo-seed";

afterEach(cleanup);

const wait = (ms: number) => act(() => new Promise((resolve) => setTimeout(resolve, ms)));

test("the page stops loading when the seeded rows do not sync before the deadline", async () => {
  const { result } = renderHook(() =>
    useDemoSeed({
      loading: false,
      empty: true,
      seed: async () => ({ seeded: true }),
      catchUp: async () => {},
      deadlineMs: 30,
    }),
  );
  await wait(5);
  expect(result.current.seeding).toBe(true);
  await wait(60);
  expect(result.current.seeding).toBe(false);
});

test("the page stops loading when the seed call does not answer before the deadline", async () => {
  const { result } = renderHook(() =>
    useDemoSeed({
      loading: false,
      empty: true,
      seed: () => new Promise(() => {}),
      catchUp: async () => {},
      deadlineMs: 30,
    }),
  );
  await wait(5);
  expect(result.current.seeding).toBe(true);
  await wait(60);
  expect(result.current.seeding).toBe(false);
});

test("the page stops loading when the pull does not finish before the deadline", async () => {
  const { result } = renderHook(() =>
    useDemoSeed({
      loading: false,
      empty: true,
      seed: async () => ({ seeded: true }),
      catchUp: () => new Promise(() => {}),
      deadlineMs: 30,
    }),
  );
  await wait(5);
  expect(result.current.seeding).toBe(true);
  await wait(60);
  expect(result.current.seeding).toBe(false);
});

test("an answer that comes after the deadline does not bring the loading state back", async () => {
  let answer: (value: { seeded: boolean }) => void = () => {};
  const { result } = renderHook(() =>
    useDemoSeed({
      loading: false,
      empty: true,
      seed: () => new Promise((resolve) => (answer = resolve)),
      catchUp: async () => {},
      deadlineMs: 30,
    }),
  );
  await wait(60);
  expect(result.current.seeding).toBe(false);
  await act(async () => answer({ seeded: true }));
  expect(result.current.seeding).toBe(false);
});
