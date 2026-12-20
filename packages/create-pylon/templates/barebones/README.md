# __APP_NAME__

A notes app on [Pylon](https://pylonsync.com): a list, an editor that saves as
you type, and live sync between tabs and devices. Pylon server-renders the
pages and serves the synced backend from one process.

## Develop

```bash
__RUN_DEV__
```

Open http://localhost:4321. The first visit makes a guest account and a
welcome note. Open the same note in a second tab and type in one of them: the
other tab shows the change. Editing a file under `app/` reloads the page.

Keys:

- `Alt+N` (`Option+N` on a Mac) makes a note.
- `/` moves to the search field.

Neither key works in a text field. There, `Option+N` types a character.

The `test` script runs the tests. The `check` script runs the type check.

## Layout

```
app.ts                        data model and manifest (the Note entity, its policy, auth)
app/(app)/layout.tsx          the frame for / and /notes/[id], and the toasts
app/(app)/notes-client.tsx    client islands: guest session, live query, writes, shortcuts
app/(app)/page.tsx            "/", the list with an empty editor pane
app/(app)/notes/[id]/page.tsx "/notes/<id>", the note in the editor
components/                   the list, the rows, the editor, the sync status, the theme toggle
components/ui/                the shadcn kit on @ui-sdk/react (do not edit)
functions/duplicateNote.ts    a server function that copies a note
lib/use-autosave.ts           autosave: changed fields only, remote changes merged per field
lib/                          search and sort, relative time, theme, the welcome note
app/internal/                 /internal/design (tokens) and /internal/components (gallery)
app/layout.tsx                root layout: the document shell and the theme script
app/globals.css               Tailwind entry point and design tokens
```

`notes-client.tsx` is the only file that calls `db` or `callFn`. A component
in `components/` takes props, so the tests in `tests/` render it with plain
data.

## How it works

- **Live data.** `db.useQuery("Note")` returns the caller's notes and
  re-renders when a note changes in any tab. The policy in `app.ts` lets a
  user read and write only their own notes.
- **Optimistic writes.** `db.insert`, `db.update` and `db.delete` change the
  local copy at once and send the change to the server. Offline, the change
  waits in a queue on the device. The footer shows the count of changes that
  are not sent.
- **Autosave.** The editor saves 400 ms after the last keystroke, when a field
  loses focus, when you go to another note, and when the tab hides or closes.
  It sends each changed field as its own write, and it does not wait for an
  earlier save. A change from another tab replaces a field only when you are not
  typing in it.
- **Offline.** Both pages declare `navigation = "client"`, so moving between
  notes needs no page request. A note made offline opens at once. A queued
  save that the server refuses later shows "Not saved" in the editor.
- **Refused changes.** The footer lists each change the server refused, with
  its note. A later save of the same field removes the older entry as soon as
  the later save is queued, so Retry cannot put old text over new text. The
  sync engine marks the replaced write (`replacedBy` in the outbox) from the
  stored queue, so the rule holds after a reload and in every tab. It does not
  use the device clock. A Retry of a refused new note does not remove the
  refused changes to that note: each keeps its Retry.
- **Server function.** Duplicate calls `functions/duplicateNote.ts` with the
  text on the screen. It reads the note with the caller's access and refuses a
  note that is not theirs.

## Grow it

- **Add a field:** add it to the `Note` entity in `app.ts`. The typed client
  and the REST and realtime API follow. No migration is necessary.
- **Add an entity:** declare another `entity()` and a `policy()`. An entity
  with no policy is denied to clients.
- **Add a route:** add `app/about/page.tsx` and open `/about`.
- **Require accounts:** email and password sign-in is built in. Enable it
  against a `User` entity, and replace `<EnsureGuest>` in
  `notes-client.tsx` with `<SignedIn>` and `<SignedOut>` from
  `@pylonsync/client`.

## Deploy

```bash
pylon deploy
```

Docs: https://docs.pylonsync.com
