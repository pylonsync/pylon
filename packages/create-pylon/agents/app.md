# Pylon app

- `app.ts` holds the data model, policies, and manifest. Server functions are in `functions/`. Pages are in `app/` (file-based SSR routes).
- The API reference is the TypeScript source in `node_modules/@pylonsync/*`. Read it before you use a name you are not sure of.
- Before you finish, run `{{PM}} run check`, `{{PM}} run test`, and `npx pylon verify`.
- `components/ui` is shadcn on the ui-sdk base (`components.json`). Add a component with `npx shadcn add <name>`; do not edit or hand-write one. `/internal/components` shows them all.
- Build screens from small components in `components/` that take props. A create or edit form is its own component in a `Dialog` or `Sheet`; confirm a delete with `AlertDialog`; put row actions in a `DropdownMenu`; switch views with `Tabs`.
- For UI work, when `.agents/skills` has them, run `break-ui`, `fix-layout-shift`, `mobile-native`, `review-animations`, then `emil-design-eng`. Apply each one's fixes before you start the next.
