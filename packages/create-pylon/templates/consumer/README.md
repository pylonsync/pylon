# __APP_NAME__

A photo-sharing app on [Pylon](https://pylonsync.com): a home feed, an
explore grid, post pages with comments, and profiles with followers and
saved posts. Likes, comments, and follows update live in every open tab.

## Develop

```bash
__RUN_DEV__
```

Open http://localhost:4321. The first visit loads eight demo people with
their posts, likes, comments, and follows, and gives you a guest profile.
Post a photo with Create, like with a double tap, and open a second tab to
watch counts change.

## Layout

```
app.ts                          data model, policies, fonts
app/(app)/layout.tsx            the app shell around every page
app/(app)/app-shell.tsx         sidebar, phone bars, new-post dialog, toasts
app/(app)/session.tsx           guest session, demo data, and profile
app/(app)/social-data.ts        live queries and every write
app/(app)/page.tsx              /            home feed
app/(app)/explore/page.tsx      /explore     every post in a grid
app/(app)/p/[id]/page.tsx       /p/:id       one post and its comments
app/(app)/u/[username]/page.tsx /u/:username a profile
components/social/              the UI: post card, dialogs, menus, tabs
components/ui/                  the shadcn kit on ui-sdk (do not edit)
lib/social.ts                   usernames, counts, feed rules (pure, tested)
lib/social-view.ts              rows joined into what each screen shows
lib/seed.ts                     the demo people and posts
lib/site.ts                     the app's name
functions/                      ensureProfile, updateProfile, createPost,
                                deletePost, addComment, seedFeed
public/images/posts/            demo photos
```

## How it works

- **Sessions.** `app/(app)/session.tsx` wraps each island in
  `<EnsureGuest>`, so every visitor gets a session without a sign-up form,
  then calls `ensureProfile` to give them a username.
- **Reads are public, writes are yours.** Every entity is readable by
  anyone except `Save`, which only its owner can see. A like, follow, or
  save must carry the caller's own id; the policies in `app.ts` refuse any
  other. Posts, comments, and profile edits go through functions, which
  check image URLs, caption length, and username rules on the server.
  `deletePost` removes a post with its comments, likes, and saves.
- **Photos.** Create uploads the file with
  `uploadFile(file, { visibility: "public" })` from `@pylonsync/react`, so
  every visitor can load it, then calls `createPost` with its URL.
- **Counts.** A like count is how many `Like` rows point at a post. The
  queries are live, so a count changes the moment someone taps.

## Grow it

- **Real accounts:** email and password are built in. Add a sign-in page and
  move a guest's profile to the account on sign-in.
- **Scale:** `app/(app)/social-data.ts` reads every row, which is fine
  for a demo. For a large network, query per screen with `where` and `limit`.
- **Launch:** delete `functions/seedFeed.ts`, `lib/seed.ts`, `tests/seed.test.ts`, and
  `public/images/`, and remove the `seedFeed` call in `app/(app)/session.tsx`.

## Deploy

```bash
pylon deploy
```

Docs: https://docs.pylonsync.com
