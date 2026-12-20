// One fake `@pylonsync/react` for every test file. Bun shares a module mock
// between the test files of a run, and the first file to register it fixes
// its exports, so each file that mocks the module uses this one. A test
// changes `fake` to answer queries and calls, and `resetFake` puts it back.
import { mock } from "bun:test";
import type { ReactNode } from "react";

type Rows = { data: unknown; loading: boolean };

const defaults = () => ({
  useQuery: (_entity: string, _options?: unknown): Rows => ({ data: [], loading: false }),
  useQueryOne: (_entity: string, _id: string): Rows => ({ data: null, loading: false }),
  /** Subscribes to replica changes, like `db.sync.store.subscribe`. Returns the stop function. */
  subscribe: (_listener: (entity?: string) => void, _entity?: string): (() => void) => () => {},
  callFn: async (_name: string, _args?: unknown): Promise<unknown> => ({}),
  insert: async (_entity: string, _row: Record<string, unknown>): Promise<string> => "new-id",
  push: (_href: string) => {},
});

export const fake = defaults();

export function resetFake() {
  Object.assign(fake, defaults());
}

mock.module("@pylonsync/react", () => ({
  Link: ({ href, children, seed: _seed, ...rest }: Record<string, unknown>) => (
    <a href={href as string} {...rest}>
      {children as ReactNode}
    </a>
  ),
  db: {
    useQuery: (entity: string, options?: unknown) => fake.useQuery(entity, options),
    useQueryOne: (entity: string, id: string) => fake.useQueryOne(entity, id),
    useMutation: () => ({ mutate: async () => ({ id: "x" }), loading: false }),
    insert: (entity: string, row: Record<string, unknown>) => fake.insert(entity, row),
    sync: {
      store: {
        subscribe: (listener: (entity?: string) => void, entity?: string) => fake.subscribe(listener, entity),
      },
    },
  },
  useRouter: () => ({ push: (href: string) => fake.push(href) }),
  init: () => {},
  configureClient: () => {},
  callFn: (name: string, args?: unknown) => fake.callFn(name, args),
  setSessionToken: async () => {},
  storageKey: (key: string) => key,
}));
