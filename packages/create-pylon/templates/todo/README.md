# __APP_NAME__

A full-stack [Pylon](https://pylonsync.com) todo app with a server-rendered page
and a live, optimistic, per-user list over a synced database.

## Develop

```bash
__RUN_DEV__
```

Open http://localhost:4321 and add a todo. It appears optimistically and syncs
to a second tab. Editing a file under `app/` reloads the page.

## Layout

```
app.ts                    data model and manifest (entities, policies, auth, routes)
app/(app)/page.tsx        "/", the server-rendered page
app/(app)/todo-app.tsx    client island: guest session, live query, writes
app/(app)/layout.tsx      the centered column and the toasts
components/               the composer, the list with All/Active/Done tabs,
                          the row menu and the edit and delete dialogs
components/ui/            the shadcn kit on @ui-sdk/react (do not edit)
lib/todos.ts              filter, count and sort helpers
app/internal/             /internal/design (tokens) and /internal/components (gallery)
app/layout.tsx            root layout: the document shell
app/globals.css           Tailwind entry point and design tokens
functions/                server functions (query, action), when you need them
```

Screens use the kit in `components/ui`. A component in `components/` takes
props and holds no `db` calls, so the tests render it with plain data.

## How it works

No login wall: `app/(app)/todo-app.tsx` wraps the list in `<EnsureGuest>`, which
POSTs `/api/auth/guest` on first load so every visitor implicitly becomes their
own user. Todos are private per browser — the `todo_access` policy in `app.ts`
gates every read and write to the owner, and `userId: field.owner()` stamps the
session's id server-side so the optimistic `db.insert("Todo", { title })` can't
be spoofed. `db.useQuery("Todo")` is a live subscription; `db.insert` /
`db.update` / `db.delete` are optimistic. Edit and delete open from the menu
on each row; delete and Clear done ask first.

To require real accounts instead, enable email/password (built in, against a
`User` entity) and swap `<EnsureGuest>` for `<SignedIn>` / `<SignedOut>` from
`@pylonsync/client`.

## Add a route

Drop a file at `app/about/page.tsx` and visit `/about`. Pages receive
`{ pathname, params, searchParams, auth, response, serverData }` from the SSR
runtime — all typed via `PageProps` from `@pylonsync/react`.

## Add data

Edit `app.ts`. Every `entity()` becomes a synced table with a REST + realtime
API and a typed client — no migrations, no resolvers.

## Deploy

```bash
pylon deploy
```

Docs: https://docs.pylonsync.com
