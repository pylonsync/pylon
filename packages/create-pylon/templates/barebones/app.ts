import {
  entity,
  field,
  policy,
  auth,
  buildManifest,
  discoverAppRoutes,
  discoverFunctions,
} from "@pylonsync/sdk";

// A note belongs to the user who made it. `userId: field.owner()` stamps the
// signed-in (here: guest) user's id on the server and refuses a forged value,
// so the client inserts `{ title, body }` and never sends a userId.
const Note = entity(
  "Note",
  {
    userId: field.string().owner(),
    title: field.string(),
    body: field.string(),
    pinned: field.boolean().default(false),
    createdAt: field.datetime().defaultNow(),
    // The client sets it on each save. The list sorts by it.
    updatedAt: field.datetime(),
  },
  { indexes: [{ name: "by_user", fields: ["userId"], unique: false }] },
);

// Notes are private to their owner. An entity with no policy is denied to
// clients, so this policy is what lets the live query and the optimistic
// writes work, and only on the caller's own rows.
const notePolicy = policy({
  name: "note_access",
  entity: "Note",
  allowRead: "auth.userId == data.userId",
  allowInsert: "auth.userId != null",
  allowUpdate: "auth.userId == data.userId",
  allowDelete: "auth.userId == data.userId",
});

// Each file in functions/ that exports a query, mutation or action becomes an
// endpoint (`/api/fn/<name>`) and a manifest entry.
const fns = await discoverFunctions();

// The manifest is the whole app: data, policies, functions and the routes
// under `app/`. `pylon dev` serves the pages and the API from one port.
const manifest = buildManifest({
  name: "__APP_NAME__",
  version: "0.1.0",
  entities: [Note],
  queries: fns.queries,
  actions: fns.actions,
  policies: [notePolicy],
  auth: auth(),
  routes: await discoverAppRoutes(),
});

// The CLI runs `bun run app.ts` and reads the manifest from stdout. Do not
// remove this line.
console.log(JSON.stringify(manifest, null, 2));

export default manifest;
