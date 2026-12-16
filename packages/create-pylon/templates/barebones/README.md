# __APP_NAME__

The smallest useful [Pylon](https://pylonsync.com) app has one entity, a live
list, and an optimistic create. Pylon server-renders the page and serves the
synced backend from one process.

## Develop

```bash
__RUN_DEV__
```

Open http://localhost:4321 and add an item. It appears optimistically and syncs
to a second tab. Editing a file under `app/` reloads the page.

## Layout

```
app.ts                       data model and manifest (the Item entity, its policy, auth)
app/(app)/page.tsx           "/", the server-rendered page
app/(app)/items-client.tsx   client island: guest session, live query, writes
app/(app)/layout.tsx         the centered column and the toasts
components/                  the item composer, list and delete confirmation
components/ui/               the shadcn kit on @ui-sdk/react (do not edit)
app/internal/                /internal/design (tokens) and /internal/components (gallery)
app/layout.tsx               root layout: the document shell
app/globals.css              Tailwind entry point and design tokens
functions/                   server functions (query, action), when you need them
```

Screens use the kit in `components/ui`. A component in `components/` takes
props and holds no `db` calls, so `tests/items.test.tsx` renders it with
plain data.

## Grow it

- **Add a field:** edit the `Item` entity in `app.ts` — the typed client and
  REST/realtime API follow, no migration.
- **Add an entity:** declare another `entity()` + a `policy()`; an entity with
  no policy is denied to clients by default.
- **Add a route:** drop `app/about/page.tsx` and visit `/about`.
- **Require accounts:** email/password is built in — enable it against a
  `User` entity and swap `<EnsureGuest>` for `<SignedIn>` / `<SignedOut>` from
  `@pylonsync/client`.

## Deploy

```bash
pylon deploy
```

Docs: https://docs.pylonsync.com
