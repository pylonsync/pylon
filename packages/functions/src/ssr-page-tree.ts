// The shape of the tree around a route's page, shared by the server render
// (ssr-runtime.ts) and the browser's hydration (the generated client runtime
// imports this file as `./page-tree`).
//
// React derives `useId` values from the tree's shape, including how many
// children each element has. Both sides give the page a fragment with two
// slots, the first one null. The server once put the page's metadata there;
// it now writes the metadata into <head> as HTML, outside the tree. The slot
// stays so the tree keeps the shape that built clients hydrate against.
//
// Both sides also wrap the tree in the server session context (see
// `withServerSession`), with the same value.
//
// No imports: the client bundler copies this file next to the runtime.

type CreateElement = (type: any, props: any, ...children: any[]) => any;

/** The page with its metadata slot. Both sides pass null for `meta`. */
export function withMetaSlot(createElement: CreateElement, Fragment: any, meta: unknown, page: unknown): any {
  return createElement(Fragment, null, meta ?? null, page);
}

/** Where the server session context lives. `@pylonsync/react` reads the same
 *  key, so the page modules and this tree share one context object. */
const SERVER_SESSION_KEY = Symbol.for("@pylonsync/react.serverSession");

/** The signed-in session the server read from the request's cookie. */
export interface ServerSession {
  userId: string;
  tenantId: string | null;
  isAdmin: boolean;
  roles: string[];
}

/**
 * Wrap the tree in the server session context. `useSession` reads it until the
 * sync engine has asked the server who the token belongs to, so a signed-in
 * page renders signed in on the server and at hydration. `session` is null for
 * anyone else, which keeps the loading state until the engine answers.
 *
 * The context value is `{ session }`. The server passes `onRead` for a request
 * with a user (signed in or guest): reading the session then marks the render
 * as one that depends on who asked, also when the session is null.
 */
export function withServerSession(
  createElement: CreateElement,
  createContext: (value: null) => any,
  session: ServerSession | null,
  tree: unknown,
  onRead?: () => void,
): any {
  const g = globalThis as any;
  const context = g[SERVER_SESSION_KEY] ?? (g[SERVER_SESSION_KEY] = createContext(null));
  const value = onRead
    ? {
        get session() {
          onRead();
          return session;
        },
      }
    : { session };
  return createElement(context.Provider, { value }, tree);
}
