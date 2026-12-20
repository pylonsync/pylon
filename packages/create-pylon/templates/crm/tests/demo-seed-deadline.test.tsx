import { afterEach, expect, test } from "bun:test";
import { act, cleanup, renderHook } from "@testing-library/react";
import { forgetSeedConfirmation, useDemoSeed } from "../lib/use-demo-seed";
import type { SeedHolds } from "../lib/seed";

afterEach(() => {
  cleanup();
  forgetSeedConfirmation();
});

const wait = (ms: number) => act(() => new Promise((resolve) => setTimeout(resolve, ms)));

const NONE: SeedHolds = { companies: 0, contacts: 0, deals: 0 };
const SEEDED: SeedHolds = { companies: 3, contacts: 4, deals: 5 };

test("the page stops loading when the rows do not arrive before the deadline", async () => {
  const { result } = renderHook(() =>
    useDemoSeed({
      scope: "u1",
      loading: false,
      holds: NONE,
      seed: async () => ({ seeded: true, holds: SEEDED }),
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
      scope: "u1",
      loading: false,
      holds: NONE,
      seed: () => new Promise(() => {}),
      deadlineMs: 30,
    }),
  );
  await wait(5);
  expect(result.current.seeding).toBe(true);
  await wait(60);
  expect(result.current.seeding).toBe(false);
});

test("an answer that comes after the deadline does not bring the loading state back", async () => {
  let answer: (value: { seeded: boolean; holds: SeedHolds }) => void = () => {};
  const { result } = renderHook(() =>
    useDemoSeed({
      scope: "u1",
      loading: false,
      holds: NONE,
      seed: () => new Promise((resolve) => (answer = resolve)),
      deadlineMs: 30,
    }),
  );
  await wait(60);
  expect(result.current.seeding).toBe(false);
  await act(async () => answer({ seeded: true, holds: SEEDED }));
  expect(result.current.seeding).toBe(false);
});

test("a first load with rows shows them at the confirm deadline when more rows do not arrive", async () => {
  const { result } = renderHook(() =>
    useDemoSeed({
      scope: "u1",
      loading: false,
      holds: { companies: 1, contacts: 0, deals: 1 },
      seed: async () => ({ seeded: false, holds: SEEDED }),
      deadlineMs: 10_000,
      confirmMs: 30,
    }),
  );
  await wait(5);
  expect(result.current.seeding).toBe(true);
  await wait(60);
  expect(result.current.seeding).toBe(false);
});

// Each CRM page mounts its own Workspace: a route change mounts the hook again.
test("a view that mounts again after a wait that timed out does not call or wait again", async () => {
  let calls = 0;
  const props = {
    scope: "u1",
    loading: false,
    holds: { companies: 1, contacts: 0, deals: 1 },
    seed: async () => {
      calls += 1;
      return { seeded: false, holds: SEEDED };
    },
    deadlineMs: 10_000,
    confirmMs: 30,
  };
  const first = renderHook(() => useDemoSeed(props));
  await wait(60);
  expect(first.result.current.seeding).toBe(false);
  first.unmount();

  const second = renderHook(() => useDemoSeed(props));
  expect(second.result.current.seeding).toBe(false);
  await wait(5);
  expect(second.result.current.seeding).toBe(false);
  expect(calls).toBe(1);
});

test("a view that mounts again after a failed call does not call or wait again", async () => {
  let calls = 0;
  const props = {
    scope: "u1",
    loading: false,
    holds: { companies: 1, contacts: 0, deals: 1 },
    seed: async (): Promise<{ seeded: boolean; holds: SeedHolds }> => {
      calls += 1;
      throw new Error("offline");
    },
  };
  const first = renderHook(() => useDemoSeed(props));
  await wait(5);
  expect(first.result.current.seeding).toBe(false);
  first.unmount();

  const second = renderHook(() => useDemoSeed(props));
  expect(second.result.current.seeding).toBe(false);
  await wait(5);
  expect(calls).toBe(1);
});

test("a change of scope while a call is in flight calls again for the new scope", async () => {
  const pending: Array<(answer: { seeded: boolean; holds: SeedHolds }) => void> = [];
  const seed = () => new Promise<{ seeded: boolean; holds: SeedHolds }>((resolve) => pending.push(resolve));
  const { result, rerender } = renderHook(
    ({ scope, holds }: { scope: string; holds: SeedHolds }) =>
      useDemoSeed({ scope, loading: false, holds, seed, deadlineMs: 10_000, confirmMs: 40 }),
    { initialProps: { scope: "u1", holds: { companies: 1, contacts: 0, deals: 0 } } },
  );
  await wait(5);
  expect(pending).toHaveLength(1);
  rerender({ scope: "u2", holds: { companies: 1, contacts: 0, deals: 0 } });
  await wait(5);
  expect(pending).toHaveLength(2);
  // u1's answer comes late and says nothing about u2's replica.
  await act(async () => pending[0]!({ seeded: false, holds: { companies: 1, contacts: 0, deals: 0 } }));
  expect(result.current.seeding).toBe(true);
  await act(async () => pending[1]!({ seeded: false, holds: { companies: 1, contacts: 0, deals: 0 } }));
  await wait(5);
  expect(result.current.seeding).toBe(false);
});

test("a call that fails after its view unmounted does not change another scope's confirmation", async () => {
  let fail: () => void = () => {};
  const first = renderHook(() =>
    useDemoSeed({
      scope: "u1",
      loading: false,
      holds: { companies: 1, contacts: 0, deals: 0 },
      seed: () => new Promise((_, reject) => (fail = () => reject(new Error("offline")))),
    }),
  );
  await wait(5);
  first.unmount();

  let calls = 0;
  const props = {
    scope: "u2",
    loading: false,
    holds: { companies: 1, contacts: 0, deals: 0 },
    seed: async () => {
      calls += 1;
      return { seeded: false, holds: { companies: 1, contacts: 0, deals: 0 } };
    },
  };
  const second = renderHook(() => useDemoSeed(props));
  await wait(5);
  expect(second.result.current.seeding).toBe(false);
  second.unmount();
  await act(async () => fail());

  const third = renderHook(() => useDemoSeed(props));
  expect(third.result.current.seeding).toBe(false);
  await wait(5);
  expect(calls).toBe(1);
});

test("a user who signs in while the replica loads gets their own call", async () => {
  const pending: Array<(answer: { seeded: boolean; holds: SeedHolds }) => void> = [];
  const seed = () => new Promise<{ seeded: boolean; holds: SeedHolds }>((resolve) => pending.push(resolve));
  const ONE: SeedHolds = { companies: 1, contacts: 0, deals: 0 };
  const { result, rerender } = renderHook(
    ({ scope, loading }: { scope: string; loading: boolean }) =>
      useDemoSeed({ scope, loading, holds: ONE, seed, deadlineMs: 10_000, confirmMs: 10_000 }),
    { initialProps: { scope: "u1", loading: false } },
  );
  await wait(5);
  rerender({ scope: "u2", loading: true });
  await act(async () => pending[0]!({ seeded: false, holds: ONE }));
  rerender({ scope: "u2", loading: false });
  await wait(5);
  expect(pending).toHaveLength(2);
  await act(async () => pending[1]!({ seeded: false, holds: ONE }));
  await wait(5);
  expect(result.current.seeding).toBe(false);
});

test("an answer right after the deadline does not start the wait again", async () => {
  let answer: (value: { seeded: boolean; holds: SeedHolds }) => void = () => {};
  const { result } = renderHook(() =>
    useDemoSeed({
      scope: "u1",
      loading: false,
      holds: NONE,
      seed: () => new Promise((resolve) => (answer = resolve)),
      deadlineMs: 30,
    }),
  );
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 30));
    answer({ seeded: true, holds: SEEDED });
  });
  await wait(20);
  expect(result.current.seeding).toBe(false);
});

test("a call from an earlier visit of the same scope does not end the current wait", async () => {
  const pending: Array<(answer: { seeded: boolean; holds: SeedHolds }) => void> = [];
  const seed = () => new Promise<{ seeded: boolean; holds: SeedHolds }>((resolve) => pending.push(resolve));
  const { result, rerender } = renderHook(
    ({ scope }: { scope: string }) =>
      useDemoSeed({ scope, loading: false, holds: NONE, seed, deadlineMs: 10_000 }),
    { initialProps: { scope: "u1" } },
  );
  await wait(5);
  rerender({ scope: "u2" });
  await wait(5);
  rerender({ scope: "u1" });
  await wait(5);
  expect(pending).toHaveLength(3);
  // The first call for u1 answers that u1 holds nothing: it is not the
  // current wait's answer.
  await act(async () => pending[0]!({ seeded: false, holds: NONE }));
  await wait(5);
  expect(result.current.seeding).toBe(true);
});
